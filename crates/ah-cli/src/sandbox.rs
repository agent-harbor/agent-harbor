// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Sandbox CLI command implementation.
//!
//! This module implements the `ah sandbox` command, which runs processes
//! inside a sandboxed environment on Linux, macOS, and Windows. Configuration is loaded
//! from the layered configuration system with the following precedence:
//!
//! CLI flags > Environment variables > CLI config file > Repo config > User config > System config
//!
//! See `specs/CLI/sandbox.md` and `specs/Sandboxing/Local-Sandboxing-on-Linux.md` for the full specifications.

use crate::agent::launch_worktree::GitWorktreeRemovedOnReturn;
use crate::tui::FsSnapshotsType;
use ah_config_types::sandbox::SandboxMode;
// Only the Linux sandbox takes resolved `[sandbox]` settings; the unit tests
// build them on every platform.
#[cfg(any(target_os = "linux", test))]
use ah_config_types::sandbox::SandboxConfig;
// Only the Linux sandbox resolves its resource defaults against the host;
// the unit tests lower settings against a fixed host on every platform.
#[cfg(any(target_os = "linux", test))]
use ah_config_types::sandbox_defaults::SandboxHostCapacity;
#[cfg(target_os = "linux")]
use ah_config_types::sandbox_defaults::resolve_sandbox_config_for_host;
use ah_fs_snapshots::{
    FsSnapshotProvider, PreparedWorkspace, SnapshotProviderKind, WorkingCopyMode,
};
#[cfg(target_os = "macos")]
use ah_fs_snapshots_daemon::client::{DaemonClient, MacosLaunchRequest};
#[cfg(target_os = "linux")]
use ah_process_output::ReliableOutput;
#[cfg(target_os = "macos")]
use ah_sandbox_macos::SbplBuilder;
use anyhow::{Context, Result};
use clap::Args;
#[cfg(target_os = "linux")]
use sandbox_core::{
    AgentHarborFsOverlayConfig, CgroupConfig, CpuLimits, MemoryLimits, PidLimits, ProcessConfig,
};
#[cfg(target_os = "macos")]
use signal_hook::{
    consts::{SIGHUP, SIGINT, SIGQUIT, SIGTERM, SIGWINCH},
    iterator::Signals,
};
#[cfg(target_os = "macos")]
use ssz::Decode;
#[cfg(target_os = "macos")]
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

#[cfg(target_os = "linux")]
const DELEGATED_SCOPE_ENV: &str = "AH_INTERNAL_CGROUP_DELEGATED_SCOPE";
#[cfg(target_os = "linux")]
const CGROUP_SUPERVISOR: &str = "ah-supervisor";

/// The `AH_FS_SNAPSHOTS_DAEMON_SOCKET` the macOS interpose sandbox pins for
/// the sandboxed process, given the value it `inherited` and this process's
/// `home`: `None` to leave the variable as it is, otherwise the socket the
/// client and the daemon resolve for this build
/// ([`ah_domain_types::DaemonPaths::socket_path_without_override`]), so the
/// child talks to the daemon this process would, and never resolves a socket
/// of its own (from a different working directory, in dev mode, it would get
/// a different workspace id).
///
/// An inherited value is kept exactly when
/// [`ah_domain_types::DaemonPaths::socket_path`] would honour it as an
/// override: non-empty and valid UTF-8. Any other value is replaced, because
/// that resolution ignores it too.
///
/// With `HOME` unset or empty nothing is pinned, as before this rule existed:
/// the macOS dev-mode socket lives under `HOME`, and
/// [`ah_domain_types::DaemonPaths::for_current_platform`] panics without it,
/// which must not abort a sandbox launch. The child then resolves the socket
/// by the same rule itself.
///
/// Only macOS calls this; it is compiled for tests everywhere because the
/// rule is platform-independent.
#[cfg(any(target_os = "macos", test))]
fn interpose_snapshots_daemon_socket_to_pin(
    inherited: Option<&std::ffi::OsStr>,
    home: Option<&std::ffi::OsStr>,
) -> Option<PathBuf> {
    if inherited
        .and_then(std::ffi::OsStr::to_str)
        .is_some_and(|socket| !socket.is_empty())
    {
        return None;
    }
    if home.is_none_or(std::ffi::OsStr::is_empty) {
        return None;
    }
    Some(ah_domain_types::DaemonPaths::for_current_platform().socket_path_without_override())
}

/// Render an error into a `tracing` field together with EVERY underlying cause.
///
/// `tracing`'s `%` sigil formats the value with its plain [`std::fmt::Display`].
/// For an [`anyhow::Error`] that renders ONLY the outermost `.context()` layer
/// and silently discards every cause beneath it, so the single line that
/// explains a failure never reaches the log: an AgentHarborFS interpose
/// provider failure logged nothing but
/// `spawning <path>\agentharborfs-winfsp-host.exe` — no OS error, nothing to
/// diagnose. Wrapping the value forwards to the ALTERNATE `Display` (`{:#}`),
/// which `anyhow` renders as `outermost: … : root cause`. See
/// <https://docs.rs/anyhow/latest/anyhow/struct.Error.html#display-representations>.
///
/// Use it at every `error = %…` site, not only the `anyhow` ones:
///
///   * it is a no-op for leaf errors (`std::io::Error`, the `thiserror` enums in
///     `ah-fs-snapshots-traits`), whose `Display` impls ignore the `#` flag, so
///     there is no rendering change to review at those sites; and
///   * it means a call whose error type LATER grows a cause chain cannot start
///     losing it silently, which is exactly how this class of defect keeps
///     coming back.
///
/// Borrowing (rather than taking by value) keeps this allocation-free and
/// usable on an error the caller still owns and re-raises afterwards.
/// `specs/Logging-Guidelines.md:94` mandates `Display` formatting for the
/// `error` field; this is that, with the causes the plain form drops.
struct ErrorChain<'a, E: ?Sized>(&'a E);

impl<E: std::fmt::Display + ?Sized> std::fmt::Display for ErrorChain<'_, E> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{:#}", self.0)
    }
}

/// `AH_TEST_WORKSPACE_CLEANUP_DELAY_MS`: a debug-build-only seam that makes
/// the sandbox's workspace removal take at least that long, standing in for
/// `git worktree remove --force` of a large checkout in the test of a stop
/// signal reaching the delegated-scope supervisor
/// (`crates/ah-cli/tests/stop_signal_git_worktree_cleanup.rs`). How long the
/// real removal takes depends on the checkout and on the host — where the
/// supervisor's former 250 ms grace was measured, a 10 000-file checkout was
/// removed in time and a 30 000-file one was not — so a test sized to a real
/// checkout would be flaky where this is not. A release build never reads it.
#[cfg(debug_assertions)]
const WORKSPACE_CLEANUP_DELAY_ENV: &str = "AH_TEST_WORKSPACE_CLEANUP_DELAY_MS";

/// Delay the workspace cleanup when a test asks for it
/// ([`WORKSPACE_CLEANUP_DELAY_ENV`]); nothing otherwise.
async fn delay_workspace_cleanup_for_tests() {
    #[cfg(debug_assertions)]
    {
        let delay = std::env::var(WORKSPACE_CLEANUP_DELAY_ENV)
            .ok()
            .and_then(|millis| millis.parse::<u64>().ok());
        if let Some(delay_ms) = delay {
            tracing::warn!(
                delay_ms,
                "delaying the workspace cleanup, for a test ({WORKSPACE_CLEANUP_DELAY_ENV})"
            );
            tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
        }
    }
}

/// `AH_TEST_FAIL_AFTER_WORKSPACE_PREPARATION`: a debug-build-only seam that
/// fails the launch right after its workspace is prepared and before the
/// platform's sandbox is built, for the test of a launch that fails there
/// (`crates/ah-cli/tests/sandbox_git_worktree_cleanup.rs`). The macOS and
/// Windows launches have steps there that fail on their own (the session
/// server, the launch outcome); the Linux launch has none a test can trip
/// from outside (`directory_exposure` refuses only a granted source, which
/// `ah sandbox` never grants; `create_sandbox` only assembles a
/// configuration). A release build never reads it.
#[cfg(debug_assertions)]
const FAIL_AFTER_WORKSPACE_PREPARATION_ENV: &str = "AH_TEST_FAIL_AFTER_WORKSPACE_PREPARATION";

/// Fail the launch after its workspace is prepared when a test asks for it
/// ([`FAIL_AFTER_WORKSPACE_PREPARATION_ENV`]); nothing otherwise.
fn fail_after_workspace_preparation_for_tests() -> Result<()> {
    #[cfg(debug_assertions)]
    if std::env::var_os(FAIL_AFTER_WORKSPACE_PREPARATION_ENV).is_some_and(|value| !value.is_empty())
    {
        anyhow::bail!(
            "the launch failed after preparing its workspace, for a test \
             ({FAIL_AFTER_WORKSPACE_PREPARATION_ENV})"
        );
    }
    Ok(())
}

struct SandboxPreparedWorkspace {
    workspace: PreparedWorkspace,
    cleanup_provider: Option<Box<dyn FsSnapshotProvider>>,
}

impl SandboxPreparedWorkspace {
    fn without_provider(workspace: PreparedWorkspace) -> Self {
        Self {
            workspace,
            cleanup_provider: None,
        }
    }

    fn with_provider(
        workspace: PreparedWorkspace,
        provider: impl FsSnapshotProvider + 'static,
    ) -> Self {
        Self {
            workspace,
            cleanup_provider: Some(Box::new(provider)),
        }
    }

    fn into_workspace(self) -> PreparedWorkspace {
        self.workspace
    }

    /// Release a workspace the sandbox never ran in (a refused or failed
    /// launch). A busy ZFS target is reported at once: nothing of this launch
    /// holds it, so waiting cannot cure it.
    ///
    /// Every caller is inside a `linux` or `windows` launch path, so on macOS
    /// the method is dead and `-D warnings` makes that a build failure -- it
    /// broke the clippy hook, and so every `.rs` commit, on an
    /// aarch64-darwin workstation. Spelled as "wherever neither launch path
    /// is compiled" rather than "on macOS" so a fourth platform inherits the
    /// right answer. Same shape as `InSandbox` in
    /// `transparent_capture_ahr.rs` (`020a0955df`).
    #[cfg_attr(not(any(target_os = "linux", target_os = "windows")), allow(dead_code))]
    async fn cleanup(&mut self, workspace_path: &Path) -> Result<()> {
        self.cleanup_with(workspace_path, false).await
    }

    /// Release the workspace right after the sandboxed command ended. The
    /// sandbox's mount namespace releases the clone's mounts asynchronously
    /// once its last process exits, so a ZFS destroy or unmount that finds the
    /// dataset busy is retried for a few seconds
    /// (`specs/Task-Resource-Management.md` § "Processes a session leaves
    /// behind"; [`crate::agent::workspace::WorkspaceCleanupArgs::run_after_session`]).
    async fn cleanup_after_session(&mut self, workspace_path: &Path) -> Result<()> {
        self.cleanup_with(workspace_path, true).await
    }

    async fn cleanup_with(&mut self, workspace_path: &Path, after_session: bool) -> Result<()> {
        if self.workspace.provider == SnapshotProviderKind::Disable {
            return Ok(());
        }
        delay_workspace_cleanup_for_tests().await;

        if self.workspace.provider == SnapshotProviderKind::Zfs {
            let cleanup = crate::agent::workspace::WorkspaceCleanupArgs {
                cleanup_token: self.workspace.cleanup_token.clone(),
                exec_path: self.workspace.exec_path.clone(),
            };
            if after_session {
                cleanup.run_after_session().await
            } else {
                cleanup.run(None).await
            }
            .context("failed to clean up durable sandbox ZFS workspace")?;
            return Ok(());
        }

        if let Some(provider) = self.cleanup_provider.take() {
            provider
                .cleanup(&self.workspace.cleanup_token)
                .context("failed to clean up sandbox workspace")?;
            // A launch-owned Git worktree is gone: nothing is left for the
            // guard of `SandboxRunArgs::run`, or for the stop path, to do.
            crate::agent::launch_worktree::forget_removed_worktree(&self.workspace);
            return Ok(());
        }

        cleanup_prepared_workspace(
            workspace_path,
            self.workspace.provider.clone(),
            &self.workspace.cleanup_token,
        );
        crate::agent::launch_worktree::forget_removed_worktree(&self.workspace);
        Ok(())
    }
}

/// A stop signal reached the launch while it prepared its workspace, before
/// there was a sandbox to pass it on to: the run is over before it began.
/// What was prepared is released — a Git worktree the launch owns through
/// the guard it would have armed, so that a failed explicit cleanup is
/// retried once from the same slot — and the launch ends by the signal, as
/// it would have without the forwarding, without running the command.
#[cfg(target_os = "linux")]
async fn stop_before_sandbox(
    signal: libc::c_int,
    prepared: Result<SandboxPreparedWorkspace>,
    workspace_path: &Path,
) -> ! {
    match prepared {
        Ok(mut prepared_workspace) => {
            let git_worktree_guard = GitWorktreeRemovedOnReturn::new(Some(&prepared_workspace));
            if let Err(error) = prepared_workspace.cleanup(workspace_path).await {
                tracing::warn!(
                    error = %ErrorChain(&error),
                    "could not release the workspace of a launch told to stop"
                );
            }
            drop(git_worktree_guard);
        }
        Err(error) => tracing::warn!(
            error = %ErrorChain(&error),
            "the workspace of a launch told to stop was not prepared"
        ),
    }
    tracing::warn!(
        signal,
        "the launch was told to stop while its workspace was prepared; ending by the signal \
         without running the command"
    );
    crate::agent::launch_wait::die_by(signal)
}

/// The sandboxed command ran and ended unsuccessfully: `ah sandbox` exits
/// with [`Self::exit_code`], the command's own code, or `128 + N` when
/// signal `N` ended it (`specs/CLI/sandbox.md` § Exit Codes;
/// MACSB-AREQ1 in `specs/Sandboxing/Local-Sandboxing-on-macOS.md`), as if
/// the command had replaced the launcher.
///
/// [`SandboxRunArgs::run`] returns it as its error once the launch has
/// cleaned up after the command, and the `ah` binary exits with its code
/// instead of the generic failure status `1`. Only the macOS arm reports a
/// failed command this way; the Linux arm keeps its `0`/`1` status
/// (`specs/REST-Service/Direct-Sandbox-Launch.md` § Exit codes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxCommandFailed {
    exit_code: i32,
    description: String,
}

impl SandboxCommandFailed {
    /// The command, which this process waited for, ended with `status`.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn from_status(status: std::process::ExitStatus) -> Self {
        Self {
            exit_code: ah_proc_contain::forward_signals::stand_in_exit_code(status),
            description: format!(
                "Failed to execute command inside sandbox: the command ended with {status}"
            ),
        }
    }

    /// The command the privileged daemon ran ended with `code`, the daemon's
    /// shell-convention status (the command's code, or `128 + N`). A code
    /// outside `1..=255`, which a process cannot exit with (`exit(256)`
    /// would read as success), is reported as `1`.
    pub fn from_daemon_code(code: i32) -> Self {
        Self {
            exit_code: if (1..=255).contains(&code) { code } else { 1 },
            description: format!("daemon-launched process exited with status {code}"),
        }
    }

    /// The status `ah sandbox` exits with.
    pub fn exit_code(&self) -> i32 {
        self.exit_code
    }
}

impl std::fmt::Display for SandboxCommandFailed {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.description)
    }
}

impl std::error::Error for SandboxCommandFailed {}

fn combine_sandbox_execution_and_workspace_cleanup<T>(
    execution: Result<T>,
    cleanup: Result<()>,
) -> Result<T> {
    match (execution, cleanup) {
        (Ok(value), Ok(())) => Ok(value),
        (Err(error), Ok(())) => Err(error),
        (Ok(_), Err(cleanup_error)) => Err(cleanup_error),
        (Err(error), Err(cleanup_error)) => Err(error.context(format!(
            "sandbox execution failed and workspace cleanup remains retryable: {cleanup_error:#}"
        ))),
    }
}

#[cfg(target_os = "linux")]
fn combine_sandbox_execution_and_cgroup_cleanup<T>(
    execution: Result<T>,
    cleanup: Result<()>,
) -> Result<T> {
    match (execution, cleanup) {
        (Ok(value), Ok(())) => Ok(value),
        (Err(error), Ok(())) => Err(error),
        (Ok(_), Err(cleanup_error)) => Err(cleanup_error),
        (Err(error), Err(cleanup_error)) => Err(error.context(format!(
            "sandbox execution failed and mandatory cgroup cleanup also failed: {cleanup_error:#}"
        ))),
    }
}

/// Enter a fresh user-owned systemd scope and return its delegated cgroup root.
///
/// The outer invocation supervises `systemd-run`, preserving the original
/// argv, environment, current directory, standard streams, signals, and
/// command status. The private marker is consumed by the inner invocation, so
/// it cannot recurse and is never inherited by the sandboxed workload.
///
/// A process that relaunches itself does not return from here: it exits with
/// the relaunched command's status ([`DelegatedRelaunchEnd::exit`]). A caller
/// that must act on how the relaunch ended first uses
/// [`acquire_delegated_scope`].
#[cfg(target_os = "linux")]
pub(crate) fn acquire_delegated_cgroup_root() -> Result<PathBuf> {
    match acquire_delegated_scope(None, &[])? {
        DelegatedScope::Entered(root) => Ok(root),
        DelegatedScope::Relaunched(end) => end.exit(),
    }
}

/// Whether [`acquire_delegated_scope`] will relaunch this process into a new
/// scope rather than enter the one it already runs in.
#[cfg(target_os = "linux")]
pub(crate) fn relaunches_into_delegated_scope() -> bool {
    std::env::var_os(DELEGATED_SCOPE_ENV).is_none()
        && !matches!(in_place_delegated_root(), Ok(Some(_)))
}

/// The delegated root this process may use where it runs, without a scope of
/// its own: the cgroup-namespace root an outer sandbox that allows nesting
/// delegated to it (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` §31.3).
///
/// - `Ok(Some(root))`: use it in place; no user manager is involved.
/// - `Ok(None)`: nothing is delegated here; ask the user manager.
/// - `Err`: refuse the launch. Either the delegation is marked but unusable
///   (fail closed: never fall back to the user manager), or this process runs
///   in an Agent Harbor sandbox that does not allow nesting, where the user
///   manager is hidden and the cgroupfs read-only, so the only useful answer
///   is which flag its creator has to pass.
#[cfg(target_os = "linux")]
fn in_place_delegated_root() -> Result<Option<PathBuf>> {
    use sandbox_core::nested_cgroups;
    match nested_cgroups::detect_in_place_root() {
        Ok(Some(root)) => Ok(Some(root)),
        Ok(None) => {
            if nested_cgroups::inside_sandbox_without_delegation(
                std::env::var_os("container").as_deref(),
            ) {
                return Err(anyhow::anyhow!(nested_cgroups::NOT_OPTED_IN_MESSAGE));
            }
            Ok(None)
        }
        Err(refusal) => Err(anyhow::Error::new(refusal)),
    }
}

/// What [`acquire_delegated_scope`] did.
#[cfg(target_os = "linux")]
pub(crate) enum DelegatedScope {
    /// This process runs in its delegated scope, whose root this is.
    Entered(PathBuf),
    /// This process relaunched itself into a scope, and the relaunch has
    /// ended; the process ends as it did ([`DelegatedRelaunchEnd::exit`]).
    Relaunched(DelegatedRelaunchEnd),
}

/// How a relaunch into a delegated scope ended, and what this process must
/// reproduce (`relaunch_in_delegated_scope`).
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RelaunchEnded {
    /// The relaunched command exited with this code.
    Exited(i32),
    /// It died by this signal without this process being told to stop.
    Signalled(libc::c_int),
    /// This process received this stop signal and terminated the scope with
    /// it.
    Stopped(libc::c_int),
}

/// The end of a relaunch, with this process's delegation signal handlers,
/// which stay registered until it exits ([`Self::exit`]).
#[cfg(target_os = "linux")]
pub(crate) struct DelegatedRelaunchEnd {
    pub(crate) ended: RelaunchEnded,
    handlers: Vec<signal_hook::SigId>,
}

#[cfg(target_os = "linux")]
impl DelegatedRelaunchEnd {
    /// How the relaunch ended, as the rule every re-run site settles a
    /// session row by reads it (`crate::agent::launch_wait::RerunOutcome`):
    /// its wait status — the relaunched command's code or signal, or for a
    /// stop the signal this process terminated the scope with — and that stop
    /// signal.
    pub(crate) fn outcome(&self) -> crate::agent::launch_wait::RerunOutcome {
        use std::os::unix::process::ExitStatusExt as _;
        let (status, stop_signal) = match self.ended {
            RelaunchEnded::Exited(code) => (std::process::ExitStatus::from_raw(code << 8), None),
            RelaunchEnded::Signalled(signal) => (std::process::ExitStatus::from_raw(signal), None),
            RelaunchEnded::Stopped(signal) => {
                (std::process::ExitStatus::from_raw(signal), Some(signal))
            }
        };
        crate::agent::launch_wait::RerunOutcome {
            status,
            stop_signal,
        }
    }

    /// End this process as the relaunch did ([`Self::outcome`]): with its
    /// exit code, or by its signal (the relaunched command's, or the stop
    /// signal this process was sent) under the default action, a core-dumping
    /// one without a core of this process's own
    /// (`crate::agent::launch_wait::exit_like`).
    pub(crate) fn exit(self) -> ! {
        let status = self.outcome().status;
        for handler in self.handlers {
            signal_hook::low_level::unregister(handler);
        }
        crate::agent::launch_wait::exit_like(status)
    }
}

/// [`acquire_delegated_cgroup_root`], returning how a relaunch ended instead
/// of exiting like it. `early` holds stop signals this process received
/// before the relaunch installed its own handlers (a launch with an adopted
/// session row handles them from before it registered the row); one waiting
/// there is acted on as if it had arrived during the relaunch.
///
/// `handover` is handed to the relaunched invocation as extra environment
/// entries when this is the outer one: state the outer invocation already
/// computed that the inner one must not compute again (the session's
/// assembled prompt,
/// `crate::agent::prompt_assembly::PROMPT_SNAPSHOT_HANDOFF_ENV`). The entries
/// are set on the relaunch command only, never in this process's environment.
#[cfg(target_os = "linux")]
pub(crate) fn acquire_delegated_scope(
    early: Option<
        &mut tokio::sync::mpsc::UnboundedReceiver<crate::agent::launch_wait::ReceivedSignal>,
    >,
    handover: &[(std::ffi::OsString, std::ffi::OsString)],
) -> Result<DelegatedScope> {
    // The relaunched invocation (marker set) is checked first: a relaunch is
    // never redirected to an in-place delegation.
    let expected_scope = match std::env::var_os(DELEGATED_SCOPE_ENV) {
        Some(value) => {
            std::env::remove_var(DELEGATED_SCOPE_ENV);
            value
                .into_string()
                .map_err(|_| anyhow::anyhow!("{DELEGATED_SCOPE_ENV} is not valid UTF-8"))?
        }
        None => {
            // Inside a sandbox that allows nesting, the delegated subtree is
            // used where it is (§31.3); it needs no relaunch and no handover.
            if let Some(root) = in_place_delegated_root()? {
                tracing::info!(
                    root = %root.display(),
                    "using the cgroup subtree delegated by the enclosing sandbox"
                );
                return Ok(DelegatedScope::Entered(root));
            }
            return relaunch_in_delegated_scope(early, handover).map(DelegatedScope::Relaunched);
        }
    };

    validate_scope_leaf(&expected_scope)?;
    let current = current_process_cgroup()?;
    if current.file_name().and_then(|name| name.to_str()) == Some(CGROUP_SUPERVISOR) {
        let root = current.parent().ok_or_else(|| {
            anyhow::anyhow!("cgroup {} has no delegated parent", current.display())
        })?;
        require_scope_leaf(root, &expected_scope)?;
        return Ok(DelegatedScope::Entered(root.to_path_buf()));
    }

    require_scope_leaf(&current, &expected_scope)?;
    move_only_self_to_supervisor(&current).map(DelegatedScope::Entered)
}

/// Let a launcher that this process re-runs (inside a path-preserving branch
/// view, see `crate::branch_context::reexec_in_bound_view`) recognise the
/// delegated scope it is already in, instead of relaunching into a second one.
///
/// [`acquire_delegated_cgroup_root`] consumed the private marker; this restores
/// it for the re-run, which consumes it again. The re-run inherits this
/// process's `ah-supervisor` leaf, which is what the marker check accepts.
#[cfg(target_os = "linux")]
pub(crate) fn hand_delegated_scope_to_rerun(root: &Path) -> Result<()> {
    // An in-place delegation keeps no state: the re-run detects it again.
    if matches!(in_place_delegated_root(), Ok(Some(ref in_place)) if in_place == root) {
        return Ok(());
    }
    let leaf = root.file_name().and_then(|name| name.to_str()).ok_or_else(|| {
        anyhow::anyhow!("delegated cgroup root {} has no scope name", root.display())
    })?;
    validate_scope_leaf(leaf)?;
    std::env::set_var(DELEGATED_SCOPE_ENV, leaf);
    Ok(())
}

/// The first systemd release whose `systemd-run` expands `$VAR`/`${VAR}` in
/// the command it runs, and so the first that accepts
/// `--expand-environment=`. Before v254, `systemd-run` passes argv through
/// unchanged and rejects that option.
#[cfg(target_os = "linux")]
const SYSTEMD_RUN_EXPANDS_ENVIRONMENT_SINCE: u32 = 254;

/// Parse the major version from `systemd-run --version`'s first line
/// (`systemd 255 (255.4-1ubuntu8)`).
#[cfg(target_os = "linux")]
fn parse_systemd_major_version(version_output: &str) -> Option<u32> {
    let first = version_output.lines().next()?;
    let mut words = first.split_whitespace();
    if words.next()? != "systemd" {
        return None;
    }
    words.next()?.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()
}

/// Whether `systemd-run` must be told not to expand `$` in the relaunched
/// argv. An unreadable version is treated as a modern systemd: the option is
/// then passed, and a systemd too old to know it refuses loudly instead of
/// silently rewriting the sandboxed command.
#[cfg(target_os = "linux")]
fn systemd_run_needs_expand_environment_off(systemd_run: &Path) -> bool {
    let mut probe = std::process::Command::new(systemd_run);
    probe.arg("--version");
    crate::tool_probe::probe_tool(probe)
        .and_then(|out| parse_systemd_major_version(&String::from_utf8_lossy(&out.stdout)))
        .is_none_or(|major| major >= SYSTEMD_RUN_EXPANDS_ENVIRONMENT_SINCE)
}

#[cfg(target_os = "linux")]
fn relaunch_in_delegated_scope(
    mut early: Option<
        &mut tokio::sync::mpsc::UnboundedReceiver<crate::agent::launch_wait::ReceivedSignal>,
    >,
    handover: &[(std::ffi::OsString, std::ffi::OsString)],
) -> Result<DelegatedRelaunchEnd> {
    use signal_hook::consts::signal::{SIGHUP, SIGINT, SIGQUIT, SIGTERM};
    use std::os::unix::process::ExitStatusExt as _;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    let unit_name = format!(
        "ah-sandbox-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    );
    let scope_leaf = format!("{unit_name}.scope");
    let systemd_run = resolve_systemd_run()?;
    let systemctl = resolve_systemctl(&systemd_run)?;
    let current_exe = std::env::current_exe()
        .context("failed to resolve the running ah executable for cgroup delegation")?;
    let original_args: Vec<_> = std::env::args_os().skip(1).collect();

    // Keep this original AH process alive as a signal/exit supervisor. A
    // direct exec of systemd-run loses that boundary: terminal SIGINT/SIGTERM
    // can kill the client while a namespace descendant remains live in the
    // transient scope. The handlers do no work themselves; the synchronous
    // loop below forwards the exact signal through systemd and verifies that
    // the unit is collected before reproducing the signal for our caller.
    let pending_signal = Arc::new(AtomicUsize::new(0));
    let signal_handlers = [SIGHUP, SIGINT, SIGQUIT, SIGTERM]
        .into_iter()
        .map(|signal| {
            signal_hook::flag::register_usize(signal, Arc::clone(&pending_signal), signal as usize)
                .with_context(|| format!("failed to register delegation signal {signal}"))
        })
        .collect::<Result<Vec<_>>>()?;

    // systemd-run >= 254 performs `$VAR`/`${VAR}` environment expansion on
    // the command it runs (substituting empty for unset or invalid names,
    // which corrupts bash `${#var}` length operators and any other literal
    // `$` in argv). Turn that off so the inner ah receives its argv
    // byte-identical. Older systemd-run does not expand and does not know
    // the option, so it gets the argv as-is. Escaping `$` as `$$` instead is
    // wrong on those older releases: the doubled `$$` reaches the sandboxed
    // shell verbatim, where it is the shell's PID.
    let mut command = std::process::Command::new(&systemd_run);
    command.args(["--user", "--scope", "--quiet", "--collect"]);
    if systemd_run_needs_expand_environment_off(&systemd_run) {
        command.arg("--expand-environment=no");
    }
    // `systemd-run --scope` execs the relaunched `ah` in place, so this child
    // *is* the inner launcher. It dies with this supervisor: a `SIGKILL`ed
    // outer `ah` (which cannot forward anything) must not leave the inner one
    // running the sandbox in its scope with nobody waiting for it. The inner
    // launcher's own death then takes the sandbox down (its setup helper and
    // namespace init carry the same death signal), and a ZFS workspace's
    // owner-liveness worker, which runs outside the scope, tears the
    // workspace down (a Git worktree has no such worker: it is left to be
    // reclaimed, which is why a *forwarded* signal waits for the inner
    // launcher's teardown, `terminate_delegated_scope`). `PR_SET_PDEATHSIG`
    // survives the exec of a non-set-ID binary and fires when the forking
    // *thread* exits; this thread waits in the loop below for as long as the
    // child runs.
    arm_death_signal(&mut command);
    command
        .arg(format!("--unit={unit_name}"))
        .arg("--property=Delegate=yes")
        .arg("--property=KillMode=control-group")
        .arg("--")
        .arg(&current_exe)
        .args(&original_args)
        .env(DELEGATED_SCOPE_ENV, &scope_leaf)
        .envs(handover.iter().map(|(key, value)| (key, value)));
    // `systemd-run --scope` execs the relaunch in place, so the descriptor reaches it.
    let handed_over = ah_proc_contain::launch_secrets::hand_to_rerun(&mut command)
        .context("handing the launch's secrets to the relaunch")?;
    let mut child = command.spawn().with_context(|| {
        format!(
            "failed to launch {} for mandatory cgroup delegation",
            systemd_run.display()
        )
    })?;
    drop(handed_over);

    loop {
        let mut signal = pending_signal.swap(0, Ordering::SeqCst) as libc::c_int;
        if signal == 0 {
            if let Some(Ok(received)) = early.as_mut().map(|early| early.try_recv()) {
                signal = received.signal;
            }
        }
        if signal != 0 {
            // The child is the inner launcher; its exit is the end of the
            // teardown the signal set off, which the scope must outlive.
            terminate_delegated_scope(&systemctl, &scope_leaf, signal, || {
                Ok(child.try_wait().context("failed to wait for systemd-run")?.is_some())
            })?;

            // systemd-run normally observes the collected scope immediately;
            // retain a small bound so a broken client cannot strand the outer
            // supervisor after the workload boundary is already gone.
            let deadline = Instant::now() + Duration::from_secs(2);
            while child.try_wait()?.is_none() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            if child.try_wait()?.is_none() {
                child.kill().context("failed to stop delegated systemd-run client")?;
                child.wait().context("failed to reap delegated systemd-run client")?;
            }
            return Ok(DelegatedRelaunchEnd {
                ended: RelaunchEnded::Stopped(signal),
                handlers: signal_handlers,
            });
        }

        if let Some(status) = child.try_wait().context("failed to wait for systemd-run")? {
            if delegated_scope_is_active(&systemctl, &scope_leaf)? {
                // The inner launcher is gone already: only its scope's
                // leftovers are stopped, with the short grace.
                terminate_delegated_scope(
                    &systemctl,
                    &scope_leaf,
                    status.signal().unwrap_or(SIGTERM),
                    || Ok(true),
                )?;
            } else {
                wait_for_delegated_scope_collection(&systemctl, &scope_leaf)?;
            }
            let ended = match (status.code(), status.signal()) {
                (Some(code), _) => Some(RelaunchEnded::Exited(code)),
                (None, Some(signal)) => Some(RelaunchEnded::Signalled(signal)),
                (None, None) => None,
            };
            if let Some(ended) = ended {
                return Ok(DelegatedRelaunchEnd {
                    ended,
                    handlers: signal_handlers,
                });
            }
            for &handler in &signal_handlers {
                signal_hook::low_level::unregister(handler);
            }
            return Err(anyhow::anyhow!(
                "systemd-run returned an unclassifiable process status {status}"
            ));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Give the child `command` spawns `PR_SET_PDEATHSIG(SIGKILL)`, closing the
/// race with this process dying between `fork` and the `prctl`
/// (<https://man7.org/linux/man-pages/man2/pr_set_pdeathsig.2const.html>).
#[cfg(target_os = "linux")]
pub(crate) fn arm_death_signal(command: &mut std::process::Command) {
    use std::os::unix::process::CommandExt as _;
    // SAFETY: `getpid` is async-signal-safe.
    let parent = unsafe { libc::getpid() };
    // SAFETY: the closure runs between fork and exec and calls only the
    // async-signal-safe `prctl`, `getppid` and `raise`.
    unsafe {
        command.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::getppid() != parent {
                // The parent died before the death signal was armed.
                libc::raise(libc::SIGKILL);
            }
            Ok(())
        });
    }
}

/// Clean up the sandbox's cgroup (`cleanup`), then record how the command
/// ended (`record`: the status file and the status), only once the cleanup
/// has succeeded: every process of the sandbox has ended with its cgroup.
/// Without that no status is recorded, and the caller sees the launcher fail.
/// A record that cannot be written is logged; the launcher's own status
/// stands.
#[cfg(target_os = "linux")]
fn record_after_cleanup(
    cleanup: impl FnOnce() -> Result<()>,
    record: Option<(&Path, std::process::ExitStatus)>,
) -> Result<()> {
    let cleaned_up = cleanup();
    if let (Some((status_file, status)), Ok(())) = (record, cleaned_up.as_ref()) {
        if let Err(err) = write_command_status_file(status_file, status) {
            tracing::warn!(
                error = %ErrorChain(&err),
                path = %status_file.display(),
                "could not record the command's exit status"
            );
        }
    }
    cleaned_up
}

/// Read and remove the workload environment a sandbox-job backend wrote for
/// this launch (`--workload-env-file`).
///
/// Removed first thing, so its values stay on disk only until the launcher
/// has them. Every name must be a valid environment name and no value may hold
/// a NUL, the rules a job request's own variables follow.
///
/// # Errors
///
/// The file cannot be read or is not a JSON object of valid names to strings.
fn take_workload_env_file(path: &Path) -> Result<Vec<(String, String)>> {
    let raw = std::fs::read(path)
        .with_context(|| format!("reading the workload environment file {}", path.display()))?;
    if let Err(err) = std::fs::remove_file(path) {
        tracing::warn!(
            error = %err,
            path = %path.display(),
            "could not remove the workload environment file after reading it"
        );
    }
    parse_workload_env(&raw)
        .with_context(|| format!("the workload environment file {}", path.display()))
}

/// The variables of a workload environment file, in name order.
fn parse_workload_env(raw: &[u8]) -> Result<Vec<(String, String)>> {
    let map: std::collections::BTreeMap<String, String> =
        serde_json::from_slice(raw).context("is not a JSON object of names to strings")?;
    for (name, value) in &map {
        if !ah_rest_api_contract::sandbox_jobs::is_valid_env_key(name) {
            anyhow::bail!("holds an invalid environment variable name {name:?}");
        }
        if value.contains('\0') {
            anyhow::bail!("holds a NUL in the value of {name}");
        }
    }
    Ok(map.into_iter().collect())
}

/// Lay a sandbox job's workload variables over the environment the workload
/// starts from, each replacing the launcher's value of the same name, as if
/// it had been the launcher's own. Windows names match without case, as the
/// OS matches them.
fn overlay_workload_env(env_vars: &mut Vec<(String, String)>, workload: Vec<(String, String)>) {
    for (name, value) in workload {
        env_vars.retain(|(existing, _)| {
            if cfg!(windows) {
                !existing.eq_ignore_ascii_case(&name)
            } else {
                existing != &name
            }
        });
        env_vars.push((name, value));
    }
}

/// Record how the sandboxed command ended (see `--command-status-file`).
/// Written to a temporary sibling and renamed, so a reader never sees a
/// partial record.
///
/// The launcher runs outside the sandbox and writes this once every process
/// of the sandbox has ended, so nothing can replace the record afterwards.
/// Nothing at either name is followed: both are reached below a descriptor
/// of their directory, held without following a link; the temporary file has
/// a name of its own, made new (`O_EXCL | O_NOFOLLOW`), and the rename
/// replaces the entry at the final name, never a file a link there names. A
/// link planted at the final name cannot turn this write onto another file,
/// and a file planted there is replaced.
#[cfg(target_os = "linux")]
fn write_command_status_file(path: &Path, status: std::process::ExitStatus) -> Result<()> {
    use std::ffi::CString;
    use std::io::Write as _;
    use std::os::fd::{AsRawFd as _, FromRawFd as _};
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    use std::os::unix::process::ExitStatusExt as _;
    let record = match (status.code(), status.signal()) {
        (Some(code), _) => serde_json::json!({ "exitCode": code }),
        (None, Some(signal)) => serde_json::json!({ "signal": signal }),
        (None, None) => anyhow::bail!("unclassifiable command status {status:?}"),
    };
    let name = path.file_name().with_context(|| format!("{} names no file", path.display()))?;
    let parent = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let directory = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(parent)
        .with_context(|| format!("opening the directory {}", parent.display()))?;
    let final_name = CString::new(name.as_bytes())?;
    // A name nothing could have planted anything at.
    let mut tmp_bytes = b".".to_vec();
    tmp_bytes.extend_from_slice(name.as_bytes());
    tmp_bytes.extend_from_slice(format!(".{}.tmp", uuid::Uuid::new_v4().simple()).as_bytes());
    let tmp_name = CString::new(tmp_bytes)?;
    let tmp = parent.join(std::ffi::OsStr::from_bytes(tmp_name.as_bytes()));
    // SAFETY: `directory` is an open descriptor and `tmp_name` a C string;
    // the returned descriptor, when valid, is owned by the `File` made from it
    // and by nothing else.
    let fd = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            tmp_name.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600 as libc::c_uint,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error())
            .with_context(|| format!("creating {}", tmp.display()));
    }
    // SAFETY: `fd` is a valid descriptor this function just opened.
    let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
    if let Err(error) = file.write_all(&serde_json::to_vec(&record)?) {
        drop(file);
        // SAFETY: as for `openat`; unlinkat removes the entry itself and
        // follows no link.
        unsafe { libc::unlinkat(directory.as_raw_fd(), tmp_name.as_ptr(), 0) };
        return Err(error).with_context(|| format!("writing {}", tmp.display()));
    }
    drop(file);
    // SAFETY: both names are C strings below the same open descriptor;
    // renameat replaces the entry at the final name and follows no link.
    let renamed = unsafe {
        libc::renameat(
            directory.as_raw_fd(),
            tmp_name.as_ptr(),
            directory.as_raw_fd(),
            final_name.as_ptr(),
        )
    };
    if renamed != 0 {
        let error = std::io::Error::last_os_error();
        // SAFETY: as for `openat`; unlinkat removes the entry itself and
        // follows no link.
        unsafe { libc::unlinkat(directory.as_raw_fd(), tmp_name.as_ptr(), 0) };
        return Err(error).with_context(|| format!("renaming into {}", path.display()));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn resolve_systemctl(systemd_run: &Path) -> Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt as _;

    let candidate = systemd_run.with_file_name("systemctl");
    let path = std::fs::canonicalize(&candidate).with_context(|| {
        format!(
            "mandatory delegation cleanup requires systemctl beside {}",
            systemd_run.display()
        )
    })?;
    let metadata = path
        .metadata()
        .with_context(|| format!("failed to inspect {}", path.display()))?;
    if !metadata.is_file() || metadata.permissions().mode() & 0o111 == 0 {
        return Err(anyhow::anyhow!(
            "mandatory delegation cleanup tool {} is not executable",
            path.display()
        ));
    }
    Ok(path)
}

/// How long the supervisor waits for the inner launcher's own exit after it
/// forwarded a stop signal to the scope, before it kills the scope. The inner
/// launcher's teardown runs in this time: it stops its sandbox and removes
/// the workspace it prepared, and a Git worktree of a large checkout takes
/// seconds to remove (`git worktree remove --force`, `git worktree prune`)
/// and, unlike a ZFS clone, has no reaper that would remove it later
/// (`specs/Task-Resource-Management.md` § "Processes", "Git worktrees").
#[cfg(target_os = "linux")]
const INNER_LAUNCHER_EXIT_BOUND: std::time::Duration = std::time::Duration::from_secs(10);

/// How long the scope may stay active after the inner launcher exited. A
/// process that is PID 1 in AH's PID namespace ignores a terminating signal
/// with its default disposition, and once the launcher is gone nothing of
/// its teardown is left to wait for; `SIGKILL` then, before `systemctl stop`,
/// which otherwise waits for the user manager's much longer stop timeout.
#[cfg(target_os = "linux")]
const SCOPE_AFTER_INNER_EXIT_BOUND: std::time::Duration = std::time::Duration::from_millis(250);

/// What the supervisor stopping its delegated scope does next.
#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScopeStopStep {
    /// The scope is no longer active: nothing left to kill.
    Inactive,
    /// Keep waiting: the inner launcher is still tearing down within its
    /// bound, or has just exited and its scope has a moment to follow.
    Wait,
    /// Kill the scope: the inner launcher has not exited within its bound,
    /// or exited and left the scope active beyond the grace after it.
    Kill,
}

/// The decision of [`terminate_delegated_scope`]'s wait, from what the
/// supervisor sees at `now`: whether the scope is still active, when it
/// forwarded the signal (`signalled_at`), and when the inner launcher — the
/// `systemd-run` child, which `--scope` exec'd into it — exited, if it has
/// (`inner_exited_at`). The inner launcher's own exit, not the scope's state,
/// is what marks the end of the teardown that must not be cut short
/// ([`INNER_LAUNCHER_EXIT_BOUND`]); only after it does the short grace for a
/// scope its PID-namespace init keeps alive apply
/// ([`SCOPE_AFTER_INNER_EXIT_BOUND`]).
#[cfg(target_os = "linux")]
fn scope_stop_step(
    now: std::time::Instant,
    signalled_at: std::time::Instant,
    inner_exited_at: Option<std::time::Instant>,
    scope_active: bool,
) -> ScopeStopStep {
    if !scope_active {
        return ScopeStopStep::Inactive;
    }
    let kill_at = match inner_exited_at {
        Some(exited_at) => exited_at + SCOPE_AFTER_INNER_EXIT_BOUND,
        None => signalled_at + INNER_LAUNCHER_EXIT_BOUND,
    };
    if now >= kill_at {
        ScopeStopStep::Kill
    } else {
        ScopeStopStep::Wait
    }
}

/// Stop the delegated scope with `signal`, giving the inner launcher's
/// teardown time to finish: `inner_launcher_exited` reports whether the inner
/// launcher has exited, which [`scope_stop_step`] decides from.
#[cfg(target_os = "linux")]
fn terminate_delegated_scope(
    systemctl: &Path,
    scope: &str,
    signal: libc::c_int,
    mut inner_launcher_exited: impl FnMut() -> Result<bool>,
) -> Result<()> {
    use std::time::{Duration, Instant};

    // First deliver the user's exact signal to every process in the delegated
    // boundary. `stop` follows to apply KillMode=control-group if a process
    // ignores it; no unrelated unit or process is ever targeted.
    let signal_status = std::process::Command::new(systemctl)
        .args(["--user", "kill", "--kill-whom=all"])
        .arg(format!("--signal={signal}"))
        .arg(scope)
        .status()
        .with_context(|| format!("failed to signal delegated scope {scope}"))?;
    let signalled_at = Instant::now();

    let mut inner_exited_at = None;
    let kill_status = loop {
        if inner_exited_at.is_none() && inner_launcher_exited()? {
            inner_exited_at = Some(Instant::now());
        }
        let scope_active = delegated_scope_is_active(systemctl, scope)?;
        match scope_stop_step(Instant::now(), signalled_at, inner_exited_at, scope_active) {
            ScopeStopStep::Inactive => break None,
            ScopeStopStep::Wait => std::thread::sleep(Duration::from_millis(10)),
            ScopeStopStep::Kill => {
                tracing::warn!(
                    scope,
                    signal,
                    inner_launcher_exited = inner_exited_at.is_some(),
                    "killing the delegated scope still active after the stop signal"
                );
                break Some(
                    std::process::Command::new(systemctl)
                        .args(["--user", "kill", "--kill-whom=all", "--signal=KILL", scope])
                        .status()
                        .with_context(|| format!("failed to kill delegated scope {scope}"))?,
                );
            }
        }
    };
    let stop_status = if delegated_scope_is_active(systemctl, scope)? {
        Some(
            std::process::Command::new(systemctl)
                .args(["--user", "stop", scope])
                .status()
                .with_context(|| format!("failed to stop delegated scope {scope}"))?,
        )
    } else {
        None
    };

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if delegated_scope_is_collected(systemctl, scope)? {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(anyhow::anyhow!(
                "delegated scope {scope} was not collected after signal {signal}; signal_status={signal_status}, kill_status={kill_status:?}, stop_status={stop_status:?}"
            ));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(target_os = "linux")]
fn wait_for_delegated_scope_collection(systemctl: &Path, scope: &str) -> Result<()> {
    use std::time::{Duration, Instant};

    let deadline = Instant::now() + Duration::from_secs(5);
    while !delegated_scope_is_collected(systemctl, scope)? {
        if Instant::now() >= deadline {
            return Err(anyhow::anyhow!(
                "delegated scope {scope} was not collected after systemd-run exited"
            ));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn delegated_scope_is_collected(systemctl: &Path, scope: &str) -> Result<bool> {
    let output = std::process::Command::new(systemctl)
        .args(["--user", "show", "--property=LoadState", "--value", scope])
        .reliable_output()
        .with_context(|| format!("failed to inspect delegated scope {scope}"))?;
    if !output.status.success() {
        return Err(anyhow::anyhow!(
            "failed to inspect delegated scope {scope}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(matches!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "not-found" | ""
    ))
}

#[cfg(target_os = "linux")]
fn delegated_scope_is_active(systemctl: &Path, scope: &str) -> Result<bool> {
    let output = std::process::Command::new(systemctl)
        .args(["--user", "show", "--property=ActiveState", "--value", scope])
        .reliable_output()
        .with_context(|| format!("failed to inspect delegated scope {scope}"))?;
    if !output.status.success() {
        return Err(anyhow::anyhow!(
            "failed to inspect delegated scope {scope}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(matches!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "active" | "activating" | "deactivating" | "reloading"
    ))
}

#[cfg(target_os = "linux")]
fn resolve_systemd_run() -> Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt as _;

    let candidates = [
        PathBuf::from("/run/current-system/sw/bin/systemd-run"),
        PathBuf::from("/usr/bin/systemd-run"),
        PathBuf::from("/bin/systemd-run"),
    ];
    for candidate in candidates {
        let Ok(path) = std::fs::canonicalize(&candidate) else {
            continue;
        };
        let Ok(metadata) = path.metadata() else {
            continue;
        };
        if metadata.is_file() && metadata.permissions().mode() & 0o111 != 0 {
            return Ok(path);
        }
    }
    Err(anyhow::anyhow!(
        "cgroup enforcement requires an executable systemd-run and a running user systemd manager"
    ))
}

/// Whether the unified-hierarchy cgroup path `cgroup` (as `/proc/<pid>/cgroup`
/// spells it after `0::`) lies inside an `ah sandbox` delegated scope.
#[cfg(target_os = "linux")]
pub(crate) fn cgroup_path_is_in_delegated_scope(cgroup: &str) -> bool {
    cgroup
        .split('/')
        .any(|part| part.starts_with("ah-sandbox-") && part.ends_with(".scope"))
}

/// The command prefix that starts a process **outside** this process's
/// delegated `ah sandbox` scope, in a transient scope of its own, or `None`
/// when this process is not in one (or no `systemd-run` is available, in
/// which case the caller starts it directly).
///
/// Why: stopping a delegated scope signals and then `SIGKILL`s every process
/// in it (`terminate_delegated_scope`, `KillMode=control-group`). A process
/// whose job is to clean up *after* that — the workspace owner-liveness worker
/// — must not be among them, or the scope stop kills both the owner and the
/// thing that tears its workspace down
/// (`issues/2026-10-25-a-killed-sandbox-job-leaves-its-branch-closure-running-for-days.org`).
/// `systemd-run --scope` registers its own pid as a new scope and then execs
/// the command, so the command keeps this process as its parent (it is still
/// reaped here) but lives in another cgroup.
#[cfg(target_os = "linux")]
pub(crate) fn escape_delegated_scope_prefix(unit_prefix: &str) -> Option<Vec<std::ffi::OsString>> {
    let raw = std::fs::read_to_string("/proc/self/cgroup").ok()?;
    let cgroup = raw.lines().find_map(|line| line.strip_prefix("0::"))?;
    if !cgroup_path_is_in_delegated_scope(cgroup) {
        return None;
    }
    let systemd_run = resolve_systemd_run().ok()?;
    let expand_off = systemd_run_needs_expand_environment_off(&systemd_run);
    let mut prefix: Vec<std::ffi::OsString> = vec![
        systemd_run.into_os_string(),
        "--user".into(),
        "--scope".into(),
        "--quiet".into(),
        "--collect".into(),
        format!("--unit={unit_prefix}-{}", uuid::Uuid::new_v4().simple()).into(),
    ];
    if expand_off {
        // Pass the worker's argv through byte-identical (see
        // `relaunch_in_delegated_scope`).
        prefix.push("--expand-environment=no".into());
    }
    prefix.push("--".into());
    Some(prefix)
}

#[cfg(target_os = "linux")]
fn validate_scope_leaf(scope: &str) -> Result<()> {
    if !scope.starts_with("ah-sandbox-")
        || !scope.ends_with(".scope")
        || scope.contains('/')
        || scope.contains("..")
    {
        return Err(anyhow::anyhow!(
            "invalid delegated cgroup scope marker {scope:?}"
        ));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn require_scope_leaf(path: &Path, expected_scope: &str) -> Result<()> {
    let observed = path.file_name().and_then(|name| name.to_str());
    if observed != Some(expected_scope) {
        return Err(anyhow::anyhow!(
            "delegated scope mismatch: expected {expected_scope:?}, current cgroup is {}",
            path.display()
        ));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn current_process_cgroup() -> Result<PathBuf> {
    let raw = std::fs::read_to_string("/proc/self/cgroup")
        .context("failed to read the current cgroup membership")?;
    let relative = raw
        .lines()
        .find_map(|line| line.strip_prefix("0::"))
        .ok_or_else(|| anyhow::anyhow!("the host does not expose a unified cgroup v2 hierarchy"))?;
    let relative_path = Path::new(relative);
    if !relative_path.is_absolute()
        || relative_path
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
    {
        return Err(anyhow::anyhow!(
            "invalid unified cgroup path {relative:?} in /proc/self/cgroup"
        ));
    }
    std::fs::canonicalize(Path::new("/sys/fs/cgroup").join(relative.trim_start_matches('/')))
        .with_context(|| format!("failed to resolve current cgroup {relative:?}"))
}

#[cfg(target_os = "linux")]
fn move_only_self_to_supervisor(root: &Path) -> Result<PathBuf> {
    let current_pid = std::process::id();
    let root_procs = read_cgroup_pids(&root.join("cgroup.procs"))?;
    if root_procs != [current_pid] {
        return Err(anyhow::anyhow!(
            "refusing to delegate populated scope {}: expected only supervisor PID {current_pid}, observed {root_procs:?}",
            root.display()
        ));
    }

    let supervisor = root.join(CGROUP_SUPERVISOR);
    std::fs::create_dir(&supervisor).with_context(|| {
        format!(
            "failed to create supervisor cgroup below delegated scope {}",
            root.display()
        )
    })?;
    if let Err(error) = std::fs::write(supervisor.join("cgroup.procs"), current_pid.to_string()) {
        let _ = std::fs::remove_dir(&supervisor);
        return Err(anyhow::Error::new(error).context(format!(
            "failed to move supervisor PID {current_pid} into {}",
            supervisor.display()
        )));
    }

    let observed = current_process_cgroup()?;
    let remaining = read_cgroup_pids(&root.join("cgroup.procs"))?;
    if observed != supervisor || !remaining.is_empty() {
        // Roll back only our own process. Never migrate an unexpected member.
        let _ = std::fs::write(root.join("cgroup.procs"), current_pid.to_string());
        let _ = std::fs::remove_dir(&supervisor);
        return Err(anyhow::anyhow!(
            "delegation setup mismatch: supervisor={}, observed={}, root members={remaining:?}",
            supervisor.display(),
            observed.display()
        ));
    }
    Ok(root.to_path_buf())
}

#[cfg(target_os = "linux")]
fn read_cgroup_pids(path: &Path) -> Result<Vec<u32>> {
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("failed to read cgroup membership from {}", path.display()))?;
    raw.lines()
        .map(|line| {
            line.parse::<u32>().with_context(|| {
                format!(
                    "invalid PID {line:?} in cgroup membership file {}",
                    path.display()
                )
            })
        })
        .collect()
}

#[cfg(target_os = "linux")]
fn parse_cgroup_size(raw: &str) -> Result<u64> {
    let (number, multiplier) = match raw.as_bytes().last().copied() {
        Some(b'k' | b'K') => (&raw[..raw.len() - 1], 1024_u64),
        Some(b'm' | b'M') => (&raw[..raw.len() - 1], 1024_u64.pow(2)),
        Some(b'g' | b'G') => (&raw[..raw.len() - 1], 1024_u64.pow(3)),
        _ => (raw, 1),
    };
    let value = number
        .parse::<u64>()
        .with_context(|| format!("invalid cgroup memory size {raw:?}"))?;
    value
        .checked_mul(multiplier)
        .ok_or_else(|| anyhow::anyhow!("cgroup memory size {raw:?} overflows u64"))
}

#[cfg(target_os = "linux")]
fn cgroup_config_for_limits(
    root: PathBuf,
    limits: &ah_config_types::sandbox::SandboxLimits,
) -> Result<CgroupConfig> {
    if limits.io_max.is_some() {
        return Err(anyhow::anyhow!(
            "sandbox.limits.io-max is configured but AH does not yet implement io.max enforcement"
        ));
    }
    let memory_high = limits.memory_high.as_deref().map(parse_cgroup_size).transpose()?;
    let memory_max = limits.memory_max.as_deref().map(parse_cgroup_size).transpose()?;
    Ok(CgroupConfig {
        cgroup_root: root,
        pids: PidLimits {
            max: limits.pids_max.map(u64::from),
        },
        memory: MemoryLimits {
            high: memory_high,
            max: memory_max,
            // Zero swap is part of the memory boundary: otherwise anonymous
            // memory can be swapped out below memory.max and evade the cap.
            swap_max: (memory_high.is_some() || memory_max.is_some()).then_some(0),
        },
        cpu: CpuLimits {
            max: limits.cpu_max.clone(),
        },
    })
}

impl std::ops::Deref for SandboxPreparedWorkspace {
    type Target = PreparedWorkspace;

    fn deref(&self) -> &Self::Target {
        &self.workspace
    }
}

/// Filesystem provider argument for internal use
#[derive(Clone, Debug)]
enum FsProviderArg {
    /// Auto-detect the best available snapshot provider
    Auto,
    /// AgentHarborFS overlay filesystem (auto-selects best mode for platform)
    AgentHarborFs,
    /// AgentHarborFS using FUSE mode (requires libfuse on Linux or macFUSE on macOS)
    AgentHarborFsFuse,
    /// AgentHarborFS using interpose mode (macOS and Windows)
    AgentHarborFsInterpose,
    /// AgentHarborFS using FSKit mode (macOS 15.4+ only)
    AgentHarborFsFskit,
    /// Git shadow commits
    Git,
    /// ZFS filesystem snapshots
    Zfs,
    /// Btrfs filesystem snapshots
    Btrfs,
    /// Disable filesystem snapshots
    Disable,
}

/// Arguments for running a command in a sandbox.
///
/// CLI flags override configuration file settings. Use environment variables
/// with the `AH_SANDBOX_*` prefix to set defaults.
///
/// # Configuration Precedence
///
/// 1. CLI flags (highest precedence)
/// 2. Environment variables (`AH_SANDBOX_*`)
/// 3. CLI config file (`--config`)
/// 4. Repo config (`.agents/config.toml`)
/// 5. User config (`~/.config/agent-harbor/config.toml`)
/// 6. System config (`/etc/agent-harbor/config.toml`)
///
/// # Example
///
/// ```sh
/// # From CLI flags
/// ah sandbox --allow-network yes -- curl https://example.com
///
/// # From config file (~/.config/agent-harbor/config.toml)
/// # [sandbox]
/// # allow-network = true
/// # limits.pids-max = 2048
/// ```
#[derive(Args, Clone, Debug, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub struct SandboxRunArgs {
    /// Deprecated: use --sandbox-profile <KIND>
    #[arg(long = "type", value_name = "KIND")]
    #[serde(skip)]
    pub deprecated_type: Option<String>,

    /// The selection flags every launching command shares
    /// (`crate::sandbox_selection`).
    #[command(flatten)]
    #[serde(skip)]
    pub selection: crate::sandbox_selection::SandboxSelectionArgs,

    /// The override flags every launching command shares.
    #[command(flatten)]
    #[serde(skip)]
    pub overrides: crate::sandbox_selection::SandboxOverrideArgs,

    /// Let the workload start its own `ah sandbox` (Linux, default: no). The
    /// sandbox delegates a cgroup subtree below its own limits, in a cgroup
    /// namespace of its own; only the creator of this sandbox can allow it
    /// (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` §31). Not one of the
    /// shared override flags: no other launching command offers nesting.
    #[arg(long = "allow-nested-sandbox", value_name = "BOOL")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_nested_sandbox: Option<String>,

    /// Accepted for compatibility and has no effect: seccomp-based file access
    /// gating is the dynamic mode (`--mode dynamic`), which enables it
    /// (`specs/Sandboxing/Sandbox-Spec.md` § The type).
    #[arg(long = "seccomp", value_name = "BOOL")]
    #[serde(skip)]
    pub seccomp: Option<String>,

    /// Path to existing AgentHarborFS daemon socket (reuses existing daemon)
    #[arg(long = "agentharborfs-socket", value_name = "PATH")]
    #[serde(skip)]
    #[allow(unused)]
    pub agentharborfs_socket: Option<PathBuf>,

    /// Reuse an existing AgentHarborFS branch instead of creating a new one.
    /// This allows files to persist across sandbox invocations.
    /// The branch ID can be obtained from `ah agent fs branch create`.
    #[arg(long = "branch", value_name = "BRANCH_ID")]
    #[serde(skip)]
    pub branch_id: Option<String>,

    /// Run through the local daemon's sandbox-job API (AH2) instead of in this
    /// process. The daemon is started on demand; output is streamed back and
    /// this command exits with the job's exit code. Equivalent to
    /// `AH_SANDBOX_VIA_DAEMON=1`. See `specs/REST-Service/Direct-Sandbox-Launch.md`.
    #[arg(long = "via-daemon")]
    #[serde(skip)]
    pub via_daemon: bool,

    /// Launch through the daemon (implies `--via-daemon`), print the created
    /// sandbox job as JSON and return immediately.
    #[arg(long = "detach")]
    #[serde(skip)]
    pub detach: bool,

    /// Start the job's workspace as a writable branch of this starting point
    /// instead of the current directory (implies `--via-daemon`; the same id
    /// `ah task --from-snapshot` takes). The daemon needs a snapshot provider
    /// that can branch (AgentHarborFS, ZFS, Btrfs).
    #[arg(long = "from-snapshot", value_name = "STARTING_POINT_ID")]
    #[serde(skip)]
    pub from_snapshot: Option<String>,

    /// Job lifetime in seconds for `--via-daemon`/`--detach` (server default
    /// when omitted); the job is destroyed when it elapses.
    #[arg(long = "ttl", value_name = "SECONDS")]
    #[serde(skip)]
    pub ttl: Option<u64>,

    /// Job name for `--via-daemon`/`--detach` (unique among live jobs).
    #[arg(long = "job-name", value_name = "NAME")]
    #[serde(skip)]
    pub job_name: Option<String>,

    /// Job label `KEY=VALUE` for `--via-daemon`/`--detach` (repeatable).
    #[arg(long = "label", value_name = "KEY=VALUE")]
    #[serde(skip)]
    pub labels: Vec<String>,

    /// Write the sandboxed command's own exit status to this file once it
    /// ends, as JSON: `{"exitCode":N}`, or `{"signal":S}` for a signal death.
    /// This command's own exit status keeps its 0/1 contract; the file is how
    /// a supervisor (the daemon's sandbox-job backend, spec
    /// `REST-Service/Direct-Sandbox-Launch.md` § Exit codes) learns the
    /// command's status without parsing logs. Absent when the command never
    /// ran (a setup failure). Linux only for now.
    #[arg(long = "command-status-file", value_name = "PATH", hide = true)]
    #[serde(skip)]
    pub command_status_file: Option<PathBuf>,

    /// Lay the variables of this file (a JSON object of names to values) over
    /// the workload's environment, then remove it. The daemon's sandbox-job
    /// backend names it: a job request's variables are the workload's, while
    /// this launcher runs with the daemon's environment, which decides its
    /// configuration and the data its sandbox hides
    /// (`REST-Service/Direct-Sandbox-Launch.md` § The launcher's
    /// environment). A launch given this file is a sandbox job's, and starts
    /// only when the path of its working directory still names that
    /// directory. The launch is refused when the file cannot be read or holds
    /// an invalid name or a NUL.
    #[arg(long = "workload-env-file", value_name = "PATH", hide = true)]
    #[serde(skip)]
    pub workload_env_file: Option<PathBuf>,

    /// Run the workload as this Agent Harbor session: export it to the
    /// workload as `AH_SESSION_ID` (a nested `ah agent start` takes it as its
    /// own session), and host the session's notification drain endpoint
    /// outside the sandbox, so a notification hook inside can drain its queue
    /// even where the sandbox denies writes to the daemon database. Never
    /// taken from an ambient `AH_SESSION_ID`, which names the enclosing
    /// session.
    #[arg(long = "session-id", value_name = "ID", env = "AH_SANDBOX_SESSION_ID")]
    #[serde(skip)]
    pub session_id: Option<String>,

    /// The organization a notification drain endpoint for the workload's
    /// session is scoped to (`crate::notification_drain::sandbox_drain_scope`).
    /// Written by the daemon from the authenticated sandbox job, whose
    /// request environment is never read for it.
    /// An interactive launch defaults to `AH_TENANT_ID`.
    #[arg(long = "notification-drain-org", value_name = "ORG", hide = true)]
    #[serde(skip)]
    pub notification_drain_org: Option<String>,

    /// The daemon database a notification drain endpoint drains from, written
    /// by the daemon for a sandbox job like `--notification-drain-org`. An
    /// interactive launch defaults to the daemon database.
    #[arg(long = "notification-drain-database", value_name = "PATH", hide = true)]
    #[serde(skip)]
    pub notification_drain_database: Option<PathBuf>,

    /// Command and arguments to run in the sandbox
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    #[serde(skip)]
    pub command: Vec<String>,
}

/// Sandbox mode CLI argument
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SandboxModeArg {
    /// Dynamic mode: interactive read allow-list with supervisor prompts
    Dynamic,
    /// Static mode: read-only with blacklists, no interactive gating
    Static,
}

/// mmap exec policy argument
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum MmapExecPolicyArg {
    Allow,
    DenyWithAllowlist,
    Deny,
}

impl From<MmapExecPolicyArg> for ah_config_types::sandbox::MmapExecPolicy {
    fn from(arg: MmapExecPolicyArg) -> Self {
        match arg {
            MmapExecPolicyArg::Allow => Self::Allow,
            MmapExecPolicyArg::DenyWithAllowlist => Self::DenyWithAllowlist,
            MmapExecPolicyArg::Deny => Self::Deny,
        }
    }
}

impl From<SandboxModeArg> for SandboxMode {
    fn from(arg: SandboxModeArg) -> Self {
        match arg {
            SandboxModeArg::Dynamic => SandboxMode::Dynamic,
            SandboxModeArg::Static => SandboxMode::Static,
        }
    }
}

impl SandboxRunArgs {
    /// `--allow-nested-sandbox`, refused off Linux
    /// (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` §31.1). There is
    /// deliberately no configuration key for it: only the creator of a
    /// sandbox decides, per launch.
    pub(crate) fn allow_nested_sandbox(&self) -> Result<bool> {
        let allowed = self
            .allow_nested_sandbox
            .as_deref()
            .map(parse_bool_flag)
            .transpose()
            .context("invalid --allow-nested-sandbox value")?
            .unwrap_or(false);
        if allowed && !cfg!(target_os = "linux") {
            anyhow::bail!(
                "--allow-nested-sandbox yes is supported only on Linux: nested sandboxes \
                 rely on cgroup v2 delegation with a cgroup namespace"
            );
        }
        Ok(allowed)
    }

    /// The deprecated `--type` alias as an extra selection.
    fn extra_selections(&self) -> Vec<crate::sandbox_selection::ExtraSelection> {
        self.deprecated_type
            .iter()
            .map(|kind| crate::sandbox_selection::ExtraSelection::deprecated_type(kind))
            .collect()
    }

    /// The spec this invocation runs under: the shared selection and override
    /// flags (and the deprecated `--type`) reduced against `config`
    /// (`crate::sandbox_selection::resolve_invocation`).
    ///
    /// # Errors
    ///
    /// The selection or resolution is refused (exit code 2).
    pub fn resolve_spec(
        &self,
        config: &ah_config_types::sandbox_profiles::EffectiveConfig,
    ) -> std::result::Result<
        crate::sandbox_selection::ResolvedSandbox,
        crate::sandbox_selection::SandboxSelectionRefused,
    > {
        let extra = self.extra_selections();
        crate::sandbox_selection::resolve_invocation(
            crate::sandbox_selection::SandboxInvocation {
                selection: &self.selection,
                overrides: &self.overrides,
                extra: &extra,
                extra_overrides: &[],
                default_profile: crate::sandbox_selection::DEFAULT_PROFILE,
            },
            config,
            &crate::sandbox_selection::process_env,
        )
    }

    /// The named profile, when the flags name one (`--type` included). Sandbox
    /// jobs run only the `local` substrate (`crate::sandbox_jobs`).
    pub fn named_profiles(&self) -> Vec<String> {
        let selection = &self.selection;
        let mut names: Vec<String> = [
            selection.sandbox_profile.clone(),
            selection.sandbox.clone().filter(|name| !name.is_empty()),
            selection.sandbox_type.clone(),
            self.deprecated_type.clone(),
        ]
        .into_iter()
        .flatten()
        .collect();
        if selection.no_sandbox {
            names.push(crate::sandbox_selection::DISABLED_PROFILE.to_string());
        }
        names
    }

    /// The spec admitted by its backend, as this invocation's launchers
    /// consume it (`crate::sandbox_selection::admit_sandbox`): the
    /// `[sandbox]` settings and, on Linux, the `local` lowering. `ah sandbox`
    /// runs only the `local` kind (`specs/CLI/sandbox.md`, SBP-M11 for the
    /// others), so another kind is refused naming the field.
    fn admitted_config(
        resolved: &crate::sandbox_selection::ResolvedSandbox,
    ) -> std::result::Result<
        crate::sandbox_selection::AdmittedSandbox,
        crate::sandbox_selection::SandboxSelectionRefused,
    > {
        crate::sandbox_selection::refuse_other_kinds(
            &resolved.spec,
            &[ah_domain_types::sandbox::SandboxKind::Local],
            "ah sandbox runs only the local kind until SBP-M11",
        )?;
        let launch_path = crate::sandbox_selection::LinuxLocalLaunchPath::Sandbox;
        let admitted = crate::sandbox_selection::admit_sandbox(
            &resolved.spec,
            &resolved.own_state,
            launch_path,
        )?;
        crate::sandbox_selection::refuse_unapplied_path_lists(resolved, launch_path)?;
        Ok(admitted)
    }

    /// Execute the sandbox run command with merged configuration.
    ///
    /// Configuration is merged with precedence: CLI flags > config file > defaults
    pub async fn run(
        self,
        fs_snapshots: Option<FsSnapshotsType>,
        config: &ah_config_types::sandbox_profiles::EffectiveConfig,
    ) -> Result<()> {
        // One reduction, before any side effect: the flags, the environment
        // and the configuration to one spec (`crate::sandbox_selection`).
        let resolved = self.resolve_spec(config)?;
        if self.selection.print_sandbox_spec {
            return crate::sandbox_selection::print_spec(&resolved.spec);
        }
        let mut fs_snapshots = fs_snapshots.unwrap_or(FsSnapshotsType::Auto);
        let phase_clock = std::time::Instant::now();
        // Read before anything is acquired: a refused value must cost
        // nothing (§31.1).
        let allow_nested_sandbox = self.allow_nested_sandbox()?;
        #[cfg(not(target_os = "linux"))]
        let _ = allow_nested_sandbox;
        tracing::info!(
            target: "ah::sandbox::phases",
            phase = "start",
            elapsed_ms = 0u64,
            "Sandbox run starting"
        );

        // The spec admitted by the local backend and lowered onto what the
        // launchers below consume; every resource key is already resolved
        // against this host.
        let admitted = Self::admitted_config(&resolved)?;
        #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
        let mut effective_config = admitted.settings.clone();
        // The one look at the links among the writable paths: every check and
        // every mount below uses what they lead to now (spec §5.4.3, "A grant
        // through a link").
        #[cfg(target_os = "linux")]
        let granted_paths = sandbox_core::process::granted_paths::GrantedPaths::resolve(
            effective_config.rw_paths.iter(),
        );
        #[cfg(target_os = "linux")]
        {
            effective_config.rw_paths = granted_paths
                .paths()
                .iter()
                .map(|path| path.to_string_lossy().into_owned())
                .collect();
        }
        #[cfg(target_os = "linux")]
        let lowering = admitted.linux_local.clone().ok_or_else(|| {
            anyhow::anyhow!("the local backend admitted the spec without its Linux lowering")
        })?;

        // Validate the effective configuration
        effective_config.validate().map_err(|e| anyhow::anyhow!("{}", e))?;

        // On Windows the workspace provider applies the hidden and overlaid
        // places, and only AgentHarborFS does: the same rule as in the
        // admission above, now with the provider this launch names.
        #[cfg(target_os = "windows")]
        if let Some((key, why)) = ah_config_types::sandbox::path_lists_refusal(
            ah_config_types::sandbox::PathListLauncher::WindowsAgentHarborFs(matches!(
                fs_snapshots,
                FsSnapshotsType::AgentHarborFs
                    | FsSnapshotsType::AgentHarborFsFuse
                    | FsSnapshotsType::AgentHarborFsInterpose
            )),
            &effective_config.blacklist_paths,
            &effective_config.overlay_paths,
        ) {
            return Err(
                crate::sandbox_selection::conflicting_settings(&resolved.spec, key, why).into(),
            );
        }

        // A nested sandbox starts by creating a user namespace, which
        // `containers = false` denies the workload (Local-Sandboxing-on-Linux
        // §9, §31.1): refused before anything is acquired, with the exit
        // code and id of a selection refusal, as sandbox-core would refuse
        // the launch itself.
        if allow_nested_sandbox && !effective_config.effective_containers() {
            return Err(crate::sandbox_selection::conflicting_settings(
                &resolved.spec,
                "allow-nested-sandbox",
                "--allow-nested-sandbox yes needs containers = true: a nested sandbox creates \
                 a user namespace, which --allow-containers no denies the workload"
                    .to_string(),
            )
            .into());
        }

        // Every Linux sandbox has default PID/memory limits, so cgroup
        // enforcement is mandatory even when the caller supplies no explicit
        // limit flags. Delegation happens before preparing a writable
        // workspace, ensuring failure is closed and side-effect free.
        #[cfg(target_os = "linux")]
        let cgroup_config = lowering.cgroup_config(acquire_delegated_cgroup_root()?);

        // Before starting another sandbox, end any of this user's sandboxes
        // whose launcher died without taking them along (a pre-fix `ah` or
        // `sbx-helper` killed by `SIGKILL`): their workloads can spin a core
        // for days and their mount namespaces keep ZFS clones busy. A few
        // milliseconds of `/proc`; never fails the launch.
        #[cfg(target_os = "linux")]
        if crate::leak_sweeper::enabled() {
            crate::leak_sweeper::sweep_orphaned_sandboxes();
        }

        // The workload may be another `ah` launch (`ah sandbox --mode static
        // -- ah agent start`) whose `$AH_HOME` this sandbox makes read-only:
        // write the built-in Extensions' on-disk copies from this side first
        // (`specs/Extensions.md` § "Built-in Extensions").
        crate::extensions_resolve::prewarm_builtin_extensions();

        let SandboxRunArgs {
            agentharborfs_socket,
            branch_id,
            command,
            command_status_file,
            workload_env_file,
            session_id: workload_session_id,
            notification_drain_org,
            notification_drain_database,
            ..
        } = self;
        let workload_env = match workload_env_file.as_deref() {
            Some(path) => take_workload_env_file(path)?,
            None => Vec::new(),
        };
        #[cfg(not(target_os = "linux"))]
        let _ = command_status_file;
        // The notification drain endpoints are hosted by the Linux arm and
        // the macOS arm's Seatbelt approach; the Windows arm builds no
        // sandbox that hides the daemon database.
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let _ = (
            workload_session_id,
            notification_drain_org,
            notification_drain_database,
        );

        // Auto-detect branch ID from environment (set by `ah agent branch enter`)
        let branch_id = branch_id.or_else(|| std::env::var("AH_BRANCH_ID").ok());

        // Branch stacking (M14): when we are launched *inside* an already-prepared
        // branch, `ah branch create --exec` / `ah branch exec` / `ah <agent>
        // --branch` export `AH_BRANCH_PATH` (where the branch is visible) and
        // `AH_BRANCH_EXEC_PATH` (where the provider made it). The branch view is
        // itself the host-isolated working copy, so the sandbox must run the
        // command *directly inside it* rather than preparing a SECOND nested
        // workspace — `specs/CLI/snapshot.md`: a nested `ah sandbox` "runs inside
        // the same branch, and does **not** prepare a second nested workspace".
        // Running in place keeps the writes in the branch and does NOT create or
        // tear down a branch we don't own.
        //
        // The variables are only a *claim*. Every descendant inherits them,
        // including one that runs outside the branch's view (a process the
        // daemon starts on the host), where `AH_BRANCH_PATH` names the source
        // tree. Trusting them there ran the command on the live dataset with
        // snapshots disabled (measured: `findmnt -T .` → `zfs_root/root/home`).
        // So the path is checked against the working copy by inode:
        // - inside the view: run in place, as before;
        // - outside it: build the same view in this sandbox (the clone bound
        //   over the source, see `branch_context::plan_view_binding`) and run
        //   there — still in the branch, still no second workspace;
        // - unknowable: refuse rather than risk the source tree.
        #[cfg_attr(not(target_os = "linux"), allow(unused_mut, unused_variables))]
        let mut inherited_view_binding: Option<crate::branch_context::ViewBinding> = None;
        let mut keep_branch_copy_visible: Option<PathBuf> = None;
        if let Some(view) = crate::branch_context::inherited_branch_view()
            .filter(|view| view.visible_path().is_dir())
        {
            use crate::branch_context::{BranchView, ViewPresence};
            let branch_path = view.visible_path().to_path_buf();
            match crate::branch_context::claim_presence(&view) {
                ViewPresence::Inside => {
                    tracing::info!(
                        branch_path = %branch_path.display(),
                        branch_id = ?branch_id,
                        "Sandbox launched inside an existing branch view; running the command \
                         directly in the branch (no nested workspace preparation)"
                    );
                    keep_branch_copy_visible =
                        crate::branch_context::provider_path_to_keep_visible();
                }
                ViewPresence::Outside => {
                    let BranchView::BoundOverSourcePath {
                        exec_path,
                        source_path,
                    } = &view
                    else {
                        unreachable!("a view at its provider path is always inside itself");
                    };
                    #[cfg(target_os = "linux")]
                    {
                        let binding = plan_sandbox_view_binding(
                            exec_path,
                            source_path,
                            &crate::branch_context::read_mount_table()?,
                            &crate::branch_context::launcher_live_paths(),
                            &effective_config,
                        )?;
                        tracing::info!(
                            branch_path = %branch_path.display(),
                            bind_source = %binding.bind_source.display(),
                            bind_target = %binding.bind_target.display(),
                            "Sandbox launched with a branch context but outside its view; \
                             binding the branch over its source inside the sandbox"
                        );
                        inherited_view_binding = Some(binding);
                    }
                    #[cfg(not(target_os = "linux"))]
                    anyhow::bail!(
                        "refusing to sandbox in branch {}: {} is the source tree here, not the \
                         branch's working copy {}, and this platform cannot bind one over the \
                         other",
                        branch_id.as_deref().unwrap_or("(unnamed)"),
                        source_path.display(),
                        exec_path.display()
                    );
                }
                ViewPresence::Unverifiable(reason) => anyhow::bail!(
                    "refusing to sandbox in branch {}: cannot confirm that {} is the branch's \
                     working copy {} and not the source tree ({reason})",
                    branch_id.as_deref().unwrap_or("(unnamed)"),
                    branch_path.display(),
                    view.provider_path().display()
                ),
            }
            // A nested launch keeps its cwd inside the branch. Only a launch
            // from outside the branch enters at the branch root.
            if !std::env::current_dir()?.starts_with(&branch_path) {
                std::env::set_current_dir(&branch_path).with_context(|| {
                    format!("Failed to chdir into branch view {}", branch_path.display())
                })?;
            }
            // The branch view already provides isolation; disabling nested
            // snapshotting makes `prepare_writable_workspace` return the branch
            // path in-place with a no-op cleanup token.
            fs_snapshots = FsSnapshotsType::Disable;
        }

        // Extract effective values from merged configuration
        let allow_network = effective_config.effective_allow_network();
        #[allow(unused_variables)]
        let allow_containers = effective_config.effective_containers();
        #[allow(unused_variables)]
        let allow_kvm = effective_config.effective_allow_kvm();
        #[allow(unused_variables)]
        let debug_enabled = effective_config.effective_debug();
        #[allow(unused_variables)]
        let seccomp = effective_config.mode == Some(SandboxMode::Dynamic);
        #[allow(unused_variables)]
        let mount_rw: Vec<PathBuf> = effective_config
            .rw_paths
            .iter()
            .map(PathBuf::from)
            // Keep the branch's working copy reachable at its provider path, so
            // launches inside this sandbox can confirm they are in the branch.
            .chain(keep_branch_copy_visible.clone())
            .collect();
        #[allow(unused_variables)]
        let overlay: Vec<PathBuf> =
            effective_config.overlay_paths.iter().map(PathBuf::from).collect();
        #[allow(unused_variables)]
        let blacklist: Vec<PathBuf> =
            effective_config.blacklist_paths.iter().map(PathBuf::from).collect();
        // Only the Linux sandbox mounts a private `/tmp` and resolves its size
        // against the host; elsewhere the setting is only logged, as set.
        #[cfg(target_os = "linux")]
        #[allow(unused_variables)]
        let tmpfs_size = resolved_tmpfs_size(&effective_config)?;
        #[cfg(not(target_os = "linux"))]
        let tmpfs_size = effective_config.tmpfs_size.clone().unwrap_or_default();
        #[allow(unused_variables)]
        let mmap_exec_policy = effective_config.effective_mmap_exec_policy();
        #[allow(unused_variables)]
        let mmap_exec_allowlist = effective_config.effective_mmap_exec_allowlist();

        #[cfg(target_os = "macos")]
        let mmap_exec_policy_launcher: ah_macos_launcher::MmapExecPolicy = match mmap_exec_policy {
            ah_config_types::sandbox::MmapExecPolicy::Allow => {
                ah_macos_launcher::MmapExecPolicy::Allow
            }
            ah_config_types::sandbox::MmapExecPolicy::DenyWithAllowlist => {
                ah_macos_launcher::MmapExecPolicy::DenyWithAllowlist
            }
            ah_config_types::sandbox::MmapExecPolicy::Deny => {
                ah_macos_launcher::MmapExecPolicy::Deny
            }
        };

        // Log effective configuration
        tracing::info!(
            mode = ?effective_config.effective_mode(),
            debug_enabled = debug_enabled,
            allow_network = allow_network,
            allow_containers = allow_containers,
            allow_kvm = allow_kvm,
            tmpfs_size = %tmpfs_size,
            mmap_exec_policy = ?mmap_exec_policy,
            "Sandbox effective configuration"
        );

        // On non-Linux/non-Windows targets, these variables are unused
        #[cfg(not(any(target_os = "linux", target_os = "windows")))]
        let _ = &allow_network;
        #[cfg(not(target_os = "linux"))]
        let _ = (
            &allow_containers,
            &allow_kvm,
            &seccomp,
            &debug_enabled,
            &mount_rw,
            &overlay,
            &tmpfs_size,
            &mmap_exec_policy,
            &mmap_exec_allowlist,
        );

        if command.is_empty() {
            return Err(anyhow::anyhow!("No command specified to run in sandbox"));
        }

        // `dunce::canonicalize`, not `Path::canonicalize`: on Windows the
        // latter answers in the verbatim `\\?\D:\…` spelling, and the session's
        // path policy (§ 5.2, `PathPolicyBuilder::workspace`) is compiled from
        // this path while every path a sandboxed program names is an ordinary
        // `D:\…` one — so nothing classified as the workspace and every write
        // to it was refused `ERROR_ACCESS_DENIED` (from 2026-10-14, db3ad1c98).
        // `dunce` resolves identically and drops the prefix whenever the
        // result is still a valid ordinary Win32 path; elsewhere it is
        // `std::fs::canonicalize`.
        let launch_path = dunce::canonicalize(
            std::env::current_dir().context("Failed to get current working directory")?,
        )
        .context("Failed to resolve launch directory")?;
        // A sandbox job's launcher starts in the directory the daemon's gate
        // opened (`REST-Service/Direct-Sandbox-Launch.md`, `workingDirectory`)
        // and from here on uses that directory by its path. So it starts only
        // when that path, opened without following a link, is still the
        // directory it is in.
        #[cfg(unix)]
        if workload_env_file.is_some() {
            use std::os::unix::fs::MetadataExt as _;
            let cwd = std::fs::metadata(".")
                .context("Failed to inspect the current working directory")?;
            crate::sandbox_job_workspace::check_path_names_directory(
                &launch_path,
                (cwd.dev(), cwd.ino()),
            )
            .map_err(|reason| {
                anyhow::anyhow!(
                    "refusing to start the sandbox job in {}: {reason}",
                    launch_path.display()
                )
            })?;
        }
        // Snapshot the workspace; preserve the independent launch cwd.
        // Git pointers cannot expand the workspace into unrelated host paths.
        #[cfg(target_os = "linux")]
        let repository_isolation =
            ah_core::repository_isolation::RepositoryIsolation::discover(&launch_path);
        #[cfg(target_os = "linux")]
        let native_source =
            repository_isolation.as_ref().ok().map(|isolation| isolation.root.clone());
        #[cfg(not(target_os = "linux"))]
        let native_source: Option<PathBuf> = None;
        // Branch context was validated above. Its creation root is the
        // workspace even when a member declares a nearer workspace marker.
        let workspace_path = match crate::branch_context::inherited_branch_view()
            .filter(|view| launch_path.starts_with(view.visible_path()))
        {
            Some(view) => view.visible_path().to_path_buf(),
            None => ah_core::repository_isolation::workspace_root(&launch_path)?,
        };

        // Compile the spec §5.2 path classes for this session.  The
        // policy is attached to the new branch by the AgentHarborFS provider
        // and consulted by agentharborfs-core at every VFS access (workspace
        // CoW, overlay-backed caches discarded at teardown, blacklisted
        // paths denied).  See
        // `specs/Sandboxing/Local-Sandboxing-on-Windows.md` §5.2.
        let session_path_policy = {
            let mut builder = ah_sandbox::PathPolicyBuilder::new().workspace(&workspace_path);
            for rw in &effective_config.rw_paths {
                builder = builder.carveout(rw);
            }
            // The names of the links that led to them, which a program can use.
            #[cfg(target_os = "linux")]
            for (name, _) in granted_paths.links() {
                builder = builder.carveout(name);
            }
            for ovl in &effective_config.overlay_paths {
                builder = builder.overlay(ovl);
            }
            for bl in &effective_config.blacklist_paths {
                builder = builder.blacklist(bl);
            }
            builder.build()
        };

        // A stop signal (`SIGHUP`, `SIGINT`, `SIGTERM`) that arrives while
        // the workspace is prepared, or after that and before the sandbox
        // installs its own forwarding when it runs the command, must not end
        // this process by the signal's default action: nothing would then
        // remove a Git worktree the launch prepared for itself. The
        // forwarding holds such a signal (there is no command to pass it on
        // to yet) and the launch acts on it once the workspace is prepared
        // (`stop_before_sandbox`). The sandbox's forwarding nests in this
        // one for as long as the command runs; a signal during the teardown
        // that follows is held likewise, so the teardown completes. (A
        // signal held between the check below and the sandbox's own
        // installation is dropped by that installation: the window is the
        // sandbox's assembly, milliseconds, and the command then runs.)
        #[cfg(target_os = "linux")]
        let _stop_signals_held = ah_proc_contain::forward_signals::Forwarding::install()
            .context("failed to install the launch's stop-signal handling")?;

        #[cfg(target_os = "linux")]
        {
            // A link in a credential folder is refused for its name too.
            let links: Vec<PathBuf> =
                granted_paths.links().iter().map(|(name, _)| name.to_path_buf()).collect();
            // `/` is refused by the name it was given, not by the one it led to.
            use crate::credentials::sandbox_hiding::launch_places;
            launch_places::refuse_whole_tree(&launch_path, &links)?;
            launch_places::refuse_credential_folders(&[], &links)?;
            launch_places::refuse_grants_that_the_command_hides(
                &launch_path,
                native_source.as_deref().unwrap_or(&workspace_path),
                &effective_config,
                &links,
            )?;
        }
        #[cfg(target_os = "linux")]
        crate::credentials::sandbox_hiding::launch_places::check_command(
            &launch_path,
            native_source.as_deref().unwrap_or(&workspace_path),
            &effective_config,
            &self.overrides.paths_named_by_the_user(),
            fs_snapshots,
        )?;
        // Off Linux no mount shows a named interpose branch, so without the
        // library the command is refused before the branch is made. (Windows
        // decides below: its device map can show one.)
        if cfg!(target_os = "macos") {
            crate::launch_copy::refuse_without_library(
                fs_snapshots != FsSnapshotsType::AgentHarborFsInterpose,
                find_agentharborfs_interpose_shim().as_deref(),
                &workspace_path,
            )?;
        }
        let prepared = prepare_workspace_with_fallback_owned(
            &workspace_path,
            fs_snapshots,
            agentharborfs_socket.as_deref(),
            branch_id.as_deref(),
            Some(session_path_policy),
            native_source.as_deref(),
        )
        .await
        .context("Failed to prepare writable workspace with any provider");
        #[cfg(target_os = "linux")]
        let prepared =
            match ah_proc_contain::forward_signals::termination_signal_received_while_forwarding() {
                None => prepared,
                Some(signal) => stop_before_sandbox(signal, prepared, &workspace_path).await,
            };
        let mut prepared_workspace = prepared?;

        // A Git worktree the launch prepared for itself must be removed
        // however the launch ends (specs/FS-Snapshots/Git-Based-Snapshots.md
        // § "Launch-owned worktrees"). Every platform's launch below removes
        // it itself after the command ends, and reports a failed removal in
        // its exit status; this guard removes it when `run` returns before
        // that, on an error between the preparation and the command's exit,
        // and registers it for the stop path. Nothing else would: unlike a
        // ZFS clone, a Git worktree has no owner-liveness reaper.
        let _git_worktree_guard = GitWorktreeRemovedOnReturn::new(Some(&prepared_workspace));

        // Native providers use the same workspace boundary as other providers.
        let workspace_path = match native_source {
            Some(root)
                if matches!(
                    prepared_workspace.provider,
                    SnapshotProviderKind::Zfs | SnapshotProviderKind::Btrfs
                ) =>
            {
                root
            }
            _ => workspace_path,
        };

        // A native clone holds the worktree and its Git metadata only when
        // both live on the snapshotted filesystem. Refuse anything else rather
        // than letting Git write the live metadata, and make every Git link
        // resolve inside the clone before the view is exposed.
        //
        // A boundary that cannot be resolved (a `.git` Git cannot open, a
        // launch inside a Git directory) is refused by any snapshot: it would
        // isolate some other repository, or none. Without a snapshot the bind
        // is the live tree either way, so that launch binds only its directory,
        // as before, and Git reports the problem itself.
        #[cfg(target_os = "linux")]
        let repository_isolation = match repository_isolation {
            Ok(isolation) => Some(isolation),
            Err(error) if prepared_workspace.provider == SnapshotProviderKind::Disable => {
                tracing::warn!(
                    launch_path = %launch_path.display(),
                    "binding only the launch directory: {error:#}"
                );
                None
            }
            Err(error) => {
                let cleanup = prepared_workspace.cleanup(&workspace_path).await;
                return combine_sandbox_execution_and_workspace_cleanup(
                    Err(error.context("Failed to prepare the sandbox's Git repository")),
                    cleanup,
                );
            }
        };
        #[cfg(target_os = "linux")]
        if let Some(isolation) = repository_isolation.as_ref().filter(|_| {
            matches!(
                prepared_workspace.provider,
                SnapshotProviderKind::Zfs | SnapshotProviderKind::Btrfs
            )
        }) {
            if let Err(error) = isolation
                .check_same_filesystem()
                .and_then(|()| isolation.relocate(&prepared_workspace.exec_path))
            {
                let cleanup = prepared_workspace.cleanup(&workspace_path).await;
                return combine_sandbox_execution_and_workspace_cleanup(
                    Err(error.context("Failed to prepare the sandbox's Git repository")),
                    cleanup,
                );
            }
        }

        tracing::info!(
            target: "ah::sandbox::phases",
            phase = "workspace_ready",
            elapsed_ms = phase_clock.elapsed().as_millis() as u64,
            provider = ?prepared_workspace.provider,
            working_copy = ?prepared_workspace.working_copy,
            "Sandbox workspace prepared"
        );

        // Log telemetry about provider selection
        tracing::info!(
            provider = ?prepared_workspace.provider,
            working_copy = ?prepared_workspace.working_copy,
            path = %prepared_workspace.exec_path.display(),
            "Prepared sandbox workspace telemetry"
        );

        // Additional structured logging for monitoring
        tracing::debug!(
            provider_kind = ?prepared_workspace.provider,
            workspace_mode = ?prepared_workspace.working_copy,
            exec_path = %prepared_workspace.exec_path.display(),
            cleanup_token = %prepared_workspace.cleanup_token,
            "Workspace preparation details"
        );

        tracing::info!(
            workspace_path = %prepared_workspace.exec_path.display(),
            working_copy = ?prepared_workspace.working_copy,
            provider = ?prepared_workspace.provider,
            fs_snapshots = ?fs_snapshots,
            "Prepared sandbox workspace"
        );

        if prepared_workspace.provider == SnapshotProviderKind::Disable {
            tracing::warn!("No filesystem snapshot provider available; using in-place workspace");
        }

        #[allow(unused)]
        let cleanup_token = prepared_workspace.cleanup_token.clone();
        let provider_kind = prepared_workspace.provider.clone();
        #[allow(unused)]
        let mut env_vars: Vec<(String, String)> = std::env::vars().collect();
        overlay_workload_env(&mut env_vars, workload_env);
        #[allow(unused)]
        let mut command = command;

        // Prepend the directory containing the current `ah` binary to PATH so
        // scripts inside the sandbox can invoke `ah` subcommands (e.g.
        // `ah agent fs snapshot`).
        if let Ok(exe) = std::env::current_exe() {
            if let Some(exe_dir) = exe.parent() {
                prepend_to_path_env_var(&mut env_vars, &exe_dir.to_string_lossy(), cfg!(windows));
            }
        }
        // A `PATH` past cmd.exe's limit breaks every bare-name command a
        // `cmd /c` script runs ("'ping' is not recognized"), inside the
        // sandbox exactly as on the host. Name the cause in the log instead
        // of leaving the child's error to be misread as a sandbox defect.
        #[cfg(windows)]
        if let Some((name, value)) =
            env_vars.iter().find(|(name, _)| name.eq_ignore_ascii_case("PATH"))
        {
            let chars = value.encode_utf16().count();
            if chars > CMD_EXE_MAX_SEARCHABLE_PATH_CHARS {
                tracing::warn!(
                    variable = %name,
                    chars,
                    limit = CMD_EXE_MAX_SEARCHABLE_PATH_CHARS,
                    "the sandboxed command's PATH is longer than cmd.exe can search; \
                     bare command names run through cmd.exe will not be found \
                     (shorten the host PATH: remove duplicate and missing entries)"
                );
            }
        }

        // Propagate the snapshot provider and daemon socket as env vars so the
        // inner `ah agent fs snapshot` can pick them up without reading the
        // /run/ah/sandbox-context init-file. The init-file path is the canonical
        // mechanism, but it's invisible to the agentharborfs-interpose shim:
        // /run is owned by host root and the shim's daemon (which lives outside
        // the sandbox's mount namespace) doesn't see the sandbox's /run tmpfs.
        // So a `cat /run/ah/sandbox-context` from inside the sandbox falls into
        // the shim's daemon-routed open path and returns ENOENT, while
        // `ls /run/ah/sandbox-context` (which the shim handles separately) sees
        // it just fine. The env var fallback in `agent/fs.rs::snapshot` avoids
        // the whole problem.
        if provider_kind != SnapshotProviderKind::Disable {
            let provider_str = match provider_kind {
                SnapshotProviderKind::Git => "git",
                SnapshotProviderKind::Zfs => "zfs",
                SnapshotProviderKind::Btrfs => "btrfs",
                SnapshotProviderKind::AgentHarborFs => "agentharborfs",
                _ => "auto",
            };
            env_vars.retain(|(k, _)| k != "AH_SNAPSHOT_PROVIDER");
            env_vars.push(("AH_SNAPSHOT_PROVIDER".to_string(), provider_str.to_string()));
            env_vars.retain(|(k, _)| k != "AH_SNAPSHOT_CLEANUP_TOKEN");
            env_vars.push((
                "AH_SNAPSHOT_CLEANUP_TOKEN".to_string(),
                cleanup_token.clone(),
            ));
        }
        if let Ok(socket) = std::env::var("AH_FS_SNAPSHOTS_DAEMON_SOCKET") {
            if !socket.is_empty() {
                env_vars.retain(|(k, _)| k != "AH_FS_SNAPSHOTS_DAEMON_SOCKET");
                env_vars.push(("AH_FS_SNAPSHOTS_DAEMON_SOCKET".to_string(), socket));
            }
        }

        // On macOS no mount shows an interpose branch (an FSKit branch is one),
        // so the command needs the library, and is bound with it below under
        // the selector that names interpose, whatever chose the transport.
        // Linux decides below, where the branch view is bound.
        #[cfg(target_os = "macos")]
        let fs_snapshots = {
            let transport = (provider_kind == SnapshotProviderKind::AgentHarborFs).then(|| {
                crate::run_sessions::agentharborfs_transport(
                    fs_snapshots,
                    &cleanup_token,
                    std::env::consts::OS,
                )
            });
            if let Err(error) = crate::launch_copy::refuse_without_library(
                transport != Some("interpose"),
                find_agentharborfs_interpose_shim().as_deref(),
                &workspace_path,
            ) {
                let cleanup = prepared_workspace.cleanup(&workspace_path).await;
                return combine_sandbox_execution_and_workspace_cleanup(Err(error), cleanup);
            }
            crate::launch_copy::selector_made_through(fs_snapshots, transport)
        };

        // When using agentharborfs-interpose, inject the interpose shim into the
        // child process via LD_PRELOAD (Linux) or DYLD_INSERT_LIBRARIES (macOS)
        // so all file I/O is intercepted through the AgentHarborFS overlay.
        if provider_kind == SnapshotProviderKind::AgentHarborFs
            && matches!(
                fs_snapshots,
                FsSnapshotsType::AgentHarborFsInterpose | FsSnapshotsType::AgentHarborFs
            )
        {
            // The classic POSIX preload trick — Linux LD_PRELOAD, macOS
            // DYLD_INSERT_LIBRARIES — doesn't apply on Windows. Windows
            // native processes ignore both env vars, AND Cygwin/MSYS
            // bash (used by Git for Windows for the agent's shell)
            // *does* honor LD_PRELOAD but parses paths with `:` as a
            // separator, so a Windows path like `D:\path\to\shim.dll`
            // gets split into `D` + `\path\to\shim.dll` and the loader
            // tries to dlopen a library literally named `D`, which
            // fails with "D: cannot open shared object file". Setting
            // LD_PRELOAD on Windows therefore turns every Cygwin
            // subprocess into a bash-fatal-error before the script
            // body even runs. The Windows-correct DLL-injection
            // mechanism is Detours via DetourCreateProcessWithDllsW
            // (handled by ah-sandbox-windows::launcher when the
            // launcher path is exercised); env-var injection is the
            // wrong tool on this platform, so we skip it here.
            #[cfg(not(target_os = "windows"))]
            if let Some(shim_path) = find_agentharborfs_interpose_shim() {
                let preload_var = if cfg!(target_os = "macos") {
                    "DYLD_INSERT_LIBRARIES"
                } else {
                    "LD_PRELOAD"
                };
                // Prepend to existing value if any.
                let existing = env_vars
                    .iter()
                    .find(|(k, _)| k == preload_var)
                    .map(|(_, v)| v.clone())
                    .unwrap_or_default();
                let merged = if existing.is_empty() {
                    shim_path.to_string_lossy().to_string()
                } else {
                    format!("{}:{}", shim_path.display(), existing)
                };
                env_vars.retain(|(k, _)| k != preload_var);
                env_vars.push((preload_var.to_string(), merged.clone()));
                tracing::info!(
                    target: "ah::sandbox::agentharborfs",
                    shim = %shim_path.display(),
                    "{preload_var}={merged}",
                );
            } else {
                tracing::warn!(
                    "AgentHarborFS interpose shim not found; file I/O interposition disabled. \
                     Build with: cargo build -p agentharborfs-interpose-shim"
                );
            }
        }

        // Sync late-bound AgentHarborFS env vars into the child's environment.
        // The provider may have set these after env_vars was collected (e.g.
        // AgentHarborFsHarness::start() sets AGENTHARBORFS_INTERPOSE_SOCKET after daemon
        // startup). Without this, the interpose shim in the child won't
        // connect to the daemon and I/O falls through to native syscalls.
        for key in [
            "AGENTHARBORFS_INTERPOSE_SOCKET",
            "AGENTHARBORFS_INTERPOSE_RUNTIME_DIR",
            "AGENTHARBORFS_INTERPOSE_WORKSPACE_ROOT",
            "AGENTHARBORFS_INTERPOSE_BACKSTORE_ROOT",
            "AGENTHARBORFS_BRANCH_ID",
        ] {
            if let Ok(val) = std::env::var(key) {
                env_vars.retain(|(k, _)| k != key);
                env_vars.push((key.to_string(), val));
            }
        }
        // The branch view of a store-backed session; a session without one
        // must not inherit a stale value. On Linux the sandbox binds the
        // branch view over the workspace, so inside it the workspace path is
        // the branch view (the view's own mount point is not visible there).
        env_vars.retain(|(k, _)| k != "AGENTHARBORFS_INTERPOSE_BRANCH_VIEW");
        if let Ok(view) = std::env::var("AGENTHARBORFS_INTERPOSE_BRANCH_VIEW") {
            #[cfg(target_os = "linux")]
            let view = std::env::var("AGENTHARBORFS_INTERPOSE_WORKSPACE_ROOT").unwrap_or(view);
            env_vars.push(("AGENTHARBORFS_INTERPOSE_BRANCH_VIEW".to_string(), view));
        }

        // Where a platform's launch fails after the preparation and before
        // its sandbox runs the command, for the test of that failure.
        fail_after_workspace_preparation_for_tests()?;

        #[cfg(target_os = "linux")]
        let result: Result<()> = {
            let exec_dir = prepared_workspace.exec_path.clone();

            // F18: Bind-mount approach for filesystem isolation.
            // For all snapshot providers (AgentHarborFS, ZFS, Btrfs, Git), when the snapshot
            // mount (exec_dir) is different from the original workspace (workspace_path),
            // we bind-mount the snapshot to the original workspace path inside the sandbox's
            // private mount namespace. This ensures path consistency - users see their original
            // project paths, not temporary mount points like /tmp/ah_zfs_mount_*.
            //
            // The key insight: if workspace_path != exec_dir, the working directory is
            // outside the snapshot mount, and we need to bind-mount the snapshot view.
            // A ZFS/Btrfs snapshot is presented whole: its dataset root over the
            // source dataset's mount point, so siblings of the launch directory
            // (a `.repo` a `.git` link points into, sibling repositories) are the
            // snapshot's copies rather than the live host's — or, under the
            // private `/tmp`, missing. A sandbox launched outside a branch's
            // view binds that branch instead (`inherited_view_binding`, above).
            let snapshot_binding = match inherited_view_binding.take() {
                Some(binding) => Ok(Some((binding, branch_id.clone()))),
                None if workspace_path != exec_dir
                    && matches!(
                        provider_kind,
                        SnapshotProviderKind::Zfs | SnapshotProviderKind::Btrfs
                    ) =>
                {
                    // `exec_dir` is the snapshot of the repository boundary
                    // (`workspace_path`); the plan is made for the launch
                    // directory inside it. A narrow plan (a Btrfs snapshot)
                    // would leave the boundary's Git metadata the host's, so
                    // it presents the whole boundary instead.
                    let live_paths = crate::branch_context::launcher_live_paths();
                    crate::branch_context::read_mount_table()
                        .and_then(|mounts| {
                            let launch_exec =
                                exec_dir.join(launch_path.strip_prefix(&workspace_path)?);
                            let binding = plan_sandbox_view_binding(
                                &launch_exec,
                                &launch_path,
                                &mounts,
                                &live_paths,
                                &effective_config,
                            )?;
                            if workspace_path.starts_with(&binding.bind_target) {
                                return Ok(binding);
                            }
                            let mut boundary = plan_sandbox_view_binding(
                                &exec_dir,
                                &workspace_path,
                                &mounts,
                                &live_paths,
                                &effective_config,
                            )?;
                            boundary.working_dir = launch_path.clone();
                            Ok(boundary)
                        })
                        .map(|binding| Some((binding, Some(cleanup_token.clone()))))
                }
                None => Ok(None),
            }
            .and_then(|planned| {
                planned
                    .map(|(binding, id)| {
                        crate::branch_context::overlay_for_binding(&binding, id).map(|overlay| {
                            // Bind the branch's whole source directory writable;
                            // the overlay supplies the same snapshot for all members.
                            let git_binds = vec![workspace_path.clone()];
                            (git_binds, binding.working_dir.clone(), overlay)
                        })
                    })
                    .transpose()
            });
            let snapshot_binding = match snapshot_binding {
                Ok(planned) => planned,
                Err(error) => {
                    // Nothing has run yet; the snapshot this launch made must not
                    // outlive the refusal.
                    let cleanup = prepared_workspace.cleanup(&workspace_path).await;
                    return combine_sandbox_execution_and_workspace_cleanup(Err(error), cleanup);
                }
            };

            // The launch directory is the writable workspace and the cwd; the
            // Git metadata outside it is bound beside it.
            let (git_binds, sandbox_working_dir, agentharborfs_overlay_config) =
                if let Some((git_binds, working_dir, overlay)) = snapshot_binding {
                    tracing::info!(
                        target: "ah::sandbox::snapshot",
                        bind_source = %overlay.branch_view_path,
                        bind_target = ?overlay.bind_target,
                        working_dir = %working_dir.display(),
                        carried = ?overlay.carried_host_paths,
                        provider = ?provider_kind,
                        "Configuring path-preserving snapshot bind-mount"
                    );
                    (git_binds, working_dir, Some(overlay))
                } else if workspace_path != exec_dir {
                    if provider_kind == SnapshotProviderKind::AgentHarborFs {
                        tracing::info!(
                            target: "ah::sandbox::agentharborfs",
                            fuse_mount = %exec_dir.display(),
                            working_dir = %workspace_path.display(),
                            "Configuring AgentHarborFS bind-mount: {} -> {}",
                            exec_dir.display(),
                            workspace_path.display()
                        );

                        // Find the FUSE mount root by looking for .agentharborfs/control
                        let fuse_mount_root = find_agentharborfs_mount_root(&exec_dir)
                            .unwrap_or_else(|| exec_dir.clone());

                        let config = Some(AgentHarborFsOverlayConfig {
                            fuse_mount_path: fuse_mount_root.to_string_lossy().to_string(),
                            branch_view_path: exec_dir.to_string_lossy().to_string(),
                            branch_id: None, // Could extract from cleanup_token if needed
                            bind_target: Some(workspace_path.to_string_lossy().into_owned()),
                            carried_host_paths: Vec::new(),
                        });

                        (vec![workspace_path.clone()], launch_path.clone(), config)
                    } else if provider_kind == SnapshotProviderKind::Git {
                        // Git worktrees are self-contained directories with a .git file
                        // pointing to the parent repo. Use the worktree directly as the
                        // working directory — don't bind-mount, or the .git reference
                        // chain breaks and snapshot_now can't find the common directory.
                        tracing::info!(
                            target: "ah::sandbox::snapshot",
                            worktree = %exec_dir.display(),
                            provider = ?provider_kind,
                            "Using git worktree directly as working directory"
                        );
                        (Vec::new(), exec_dir.clone(), None)
                    } else {
                        // ZFS and Btrfs were planned above; any other provider whose
                        // copy sits elsewhere is bound over the launch directory.
                        tracing::info!(
                            target: "ah::sandbox::snapshot",
                            snapshot_mount = %exec_dir.display(),
                            working_dir = %workspace_path.display(),
                            provider = ?provider_kind,
                            "Configuring snapshot bind-mount: {} -> {}",
                            exec_dir.display(),
                            workspace_path.display()
                        );
                        let config = Some(AgentHarborFsOverlayConfig {
                            fuse_mount_path: exec_dir.to_string_lossy().to_string(),
                            branch_view_path: exec_dir.to_string_lossy().to_string(),
                            branch_id: Some(cleanup_token.clone()),
                            bind_target: None,
                            carried_host_paths: Vec::new(),
                        });

                        // Use original workspace path as working directory
                        (vec![workspace_path.clone()], launch_path.clone(), config)
                    }
                } else {
                    // The workspace is the live tree (`--fs-snapshots disable`
                    // or an in-place provider): its Git metadata is the host's,
                    // bound only as `live_git_binds` allows.
                    let git_binds = live_git_binds(&launch_path, Some(&provider_kind));
                    (
                        git_binds,
                        exec_dir.join(launch_path.strip_prefix(&workspace_path)?),
                        None,
                    )
                };
            // The branch view bound over the workspace keeps the command's
            // writes in the branch with or without the interpose library. An
            // interpose session without that bind has only the library.
            let library_only = provider_kind == SnapshotProviderKind::AgentHarborFs
                && agentharborfs_overlay_config.is_none()
                && crate::run_sessions::agentharborfs_transport(
                    fs_snapshots,
                    &cleanup_token,
                    std::env::consts::OS,
                ) == "interpose";
            if let Err(error) = crate::launch_copy::refuse_without_library(
                !library_only,
                find_agentharborfs_interpose_shim().as_deref(),
                &workspace_path,
            ) {
                let cleanup = prepared_workspace.cleanup(&workspace_path).await;
                return combine_sandbox_execution_and_workspace_cleanup(Err(error), cleanup);
            }
            // The repository root this launch itself grants for its working
            // directory in place (`live_git_binds`), named to the sandbox:
            // inside a copy it counts as the session's own only as sandbox-core
            // allows (`with_own_workspace_root`).
            let own_workspace_root = match (&agentharborfs_overlay_config, git_binds.as_slice()) {
                (None, [root]) => Some(root.clone()),
                _ => None,
            };
            let mount_rw: Vec<PathBuf> = mount_rw.iter().cloned().chain(git_binds).collect();

            tracing::info!(
                workspace_path = %sandbox_working_dir.display(),
                command = ?command,
                allow_network = allow_network,
                allow_containers = allow_containers,
                allow_kvm = allow_kvm,
                seccomp = seccomp,
                debug_enabled = debug_enabled,
                mount_rw = ?mount_rw,
                overlay = ?overlay,
                snapshot_bind_mount = agentharborfs_overlay_config.is_some(),
                "Running command inside sandbox workspace"
            );

            set_child_pwd_to_working_dir(&mut env_vars, &sandbox_working_dir);

            // The notification hook's drain endpoint, hosted HERE — outside
            // the sandbox — when the workload runs as a known session
            // (`crate::notification_drain`, "Hosted by the launcher that
            // builds the sandbox"). A hook inside drains by advancing a cursor
            // in the daemon database, which the static posture denies to
            // everything in the sandbox, including a nested `ah agent start`
            // that would otherwise host the endpoint itself. So this process
            // binds one for the session, carries its directory in read-only,
            // and hands it down; the nested launch binds its hook to it. It
            // lives until the workload exits, when it is dropped with this
            // scope.
            let mut ipc_endpoint_dirs = ah_endpoint_dirs_from_env();
            let notification_drain_endpoints = bind_sandbox_drain_endpoints(
                workload_session_id.as_deref(),
                notification_drain_org.as_deref(),
                notification_drain_database.as_deref(),
            );
            sandbox_drain_handoff_env(
                workload_session_id.as_deref(),
                &notification_drain_endpoints,
            )
            .apply_to(&mut env_vars);
            for endpoint in &notification_drain_endpoints {
                ipc_endpoint_dirs.push(endpoint.socket_dir().to_path_buf());
            }

            // SDS7: `ah sandbox run` grants no data source, so every configured
            // directory source is hidden from what it runs.
            let mut data_source_hidden = crate::agent::data_source_grant::directory_exposure(
                &crate::data_access_cmd::configured_data_access_policy(),
                &[],
                &[],
            )?
            .hidden;
            // The spec's host view: what is outside it is hidden in every
            // posture, as Agent Harbor's own state is. The working directory,
            // the writable and overlay paths and the endpoint directories the
            // launch carries in stay. Kept apart from the hidden places above
            // and below: they are covered first (`SandboxArgs::host_view_hidden`).
            let mut host_view_keep = vec![sandbox_working_dir.clone()];
            host_view_keep.extend(mount_rw.iter().cloned());
            host_view_keep.extend(ipc_endpoint_dirs.iter().cloned());
            let host_view_hidden =
                lowering.host_view_hidden_paths(&host_view_keep).map_err(anyhow::Error::msg)?;
            // The homes managed for agents, and the credential registry where
            // the host's configuration puts it.
            data_source_hidden.extend(crate::credentials::sandbox_hiding::hidden_login_paths(
                &sandbox_working_dir,
                &[mount_rw.as_slice(), overlay.as_slice()].concat(),
                &self.overrides.paths_named_by_the_user(),
            )?);
            // The spec's egress: an allowlist is an uplink behind the
            // deny-by-default firewall; `ah sandbox` runs no egress broker, so
            // a brokered sandbox has no route out.
            let egress = lowering.egress(false).map_err(anyhow::Error::msg)?;
            // Use the new SandboxArgs struct instead of deprecated function
            let mut sandbox = create_sandbox(SandboxArgs {
                allow_network,
                allow_containers,
                allow_kvm,
                seccomp,
                seccomp_debug: debug_enabled,
                mount_rw: &mount_rw,
                overlay: &overlay,
                working_dir: Some(sandbox_working_dir.as_path()),
                cgroup: cgroup_config,
                static_mode: effective_config.effective_mode() == SandboxMode::Static,
                blacklist: &blacklist,
                ipc_endpoint_dirs: &ipc_endpoint_dirs,
                data_source_hidden: &data_source_hidden,
                host_view_hidden: &host_view_hidden,
                data_source_read_only: &[],
                // A sandbox job: the daemon names its own database here, as
                // it does for the drain, so the launcher never resolves it
                // from an environment. An interactive launch resolves its
                // daemon from its own environment.
                agent_harbor_daemon_dir: notification_drain_database
                    .as_deref()
                    .and_then(Path::parent)
                    .filter(|dir| dir.is_absolute()),
                allow_nested_sandbox,
            })?
            .with_granted_paths(granted_paths.clone())
            // The branch's copy granted at its provider path is this
            // session's own copy, verified above.
            .with_own_snapshot_copy(keep_branch_copy_visible.clone())
            .with_own_workspace_root(own_workspace_root.clone())
            .with_own_copy_origin(crate::branch_context::own_copy_origin())
            .with_process_config({
                // Build sandbox context file so `ah agent fs snapshot` inside the
                // sandbox can use the correct provider without auto-detection.
                // Written to /tmp/.ah-sandbox-context in the sandbox's private tmpfs.
                let mut init_files = Vec::new();
                if provider_kind != SnapshotProviderKind::Disable {
                    let provider_str = match provider_kind {
                        SnapshotProviderKind::Git => "git",
                        SnapshotProviderKind::Zfs => "zfs",
                        SnapshotProviderKind::Btrfs => "btrfs",
                        SnapshotProviderKind::AgentHarborFs => "agentharborfs",
                        _ => "auto",
                    };
                    let daemon_socket = std::env::var("AH_FS_SNAPSHOTS_DAEMON_SOCKET")
                        .unwrap_or_default();
                    let context = format!(
                        "{{\n  \"provider\": \"{provider_str}\",\n  \"workspace_token\": \"{cleanup_token}\",\n  \"daemon_socket\": \"{daemon_socket}\"\n}}\n"
                    );
                    init_files.push((
                        ah_snapshot_service::SANDBOX_CONTEXT_PATH.to_string(),
                        context,
                    ));
                }

                // When the AgentHarborFS interpose driver is active, its
                // per-session runtime dir (containing the daemon socket) is
                // exported via `AGENTHARBORFS_INTERPOSE_RUNTIME_DIR`.  Forward it
                // to sandbox-core so the directory survives any tmpfs
                // shadowing applied to its parent (typically `/run` when
                // `init_files` target `/run/ah/sandbox-context`).  Without
                // this preservation step the LD_PRELOAD shim inside the
                // sandbox cannot reach the daemon's unix socket and every
                // path operation fails with EIO.
                //
                // A sandbox started by a process bound to an interpose branch
                // (`ah branch exec`) keeps that binding for what it runs, so
                // the directory holding the branch's daemon endpoint (and the
                // branch view beside it) must survive the same way.
                let agentharborfs_interpose_runtime_dir =
                    std::env::var("AGENTHARBORFS_INTERPOSE_RUNTIME_DIR")
                        .ok()
                        .filter(|s| !s.is_empty())
                        .or_else(inherited_interpose_runtime_dir);

                ProcessConfig {
                    command,
                    working_dir: Some(sandbox_working_dir.to_string_lossy().to_string()),
                    env: env_vars,
                    tmpfs_size: Some(tmpfs_size.clone()),
                    net_isolation: true,
                    allow_internet: egress.allow_internet,
                    agentharborfs_overlay: agentharborfs_overlay_config,
                    agentharborfs_interpose_runtime_dir,
                    allow_containers,
                    init_files,
                    // The spec's allowlist (no Extension posture applies to
                    // `ah sandbox`): its hosts through the filtering resolver,
                    // its address ranges below.
                    egress_allowlist_ips: Vec::new(),
                    egress_allowlist_hosts: egress.hosts.clone(),
                    dns_upstream: None,
                    dns_min_ttl_secs: None,
                    resolver_control_fd: None,
                }
            })
            .with_egress_allowlist_networks(egress.networks.clone())
            // This process is the sandbox's stand-in: `SIGHUP`/`SIGINT`/
            // `SIGTERM` are passed on to the sandbox so this process survives
            // them and still tears the workspace down below, and the sandbox
            // dies with this process even when it is `SIGKILL`ed (the setup
            // helper and the PID-namespace init carry `PR_SET_PDEATHSIG`; the
            // init's death kills the whole namespace). Without it a killed
            // `ah sandbox` left its setup helper reparented to init and the
            // workload running for days
            // (`issues/2026-10-24-leaked-safety-harness-sandboxes-spin-for-hours-and-pin-zfs-branch-snapshots.org`).
            .with_launcher_lifecycle();

            tracing::info!(
                target: "ah::sandbox::phases",
                phase = "sandbox_ready",
                elapsed_ms = phase_clock.elapsed().as_millis() as u64,
                "Sandbox namespace configured"
            );

            tracing::info!(
                target: "ah::sandbox::phases",
                phase = "command_start",
                elapsed_ms = phase_clock.elapsed().as_millis() as u64,
                "Executing command in sandbox"
            );

            // The command's status, recorded only once nothing of the sandbox
            // runs any more (below), so no process of it can replace the record.
            let mut command_status = None;
            let exec_result = match command_status_file.as_deref() {
                None => sandbox.exec_process().await,
                Some(_) => match sandbox.exec_process_status().await {
                    Ok(status) => {
                        command_status = Some(status);
                        if status.success() {
                            Ok(())
                        } else {
                            Err(sandbox_core::error::Error::Execution(
                                sandbox_core::process::describe_child_exit(status),
                            ))
                        }
                    }
                    Err(err) => Err(err),
                },
            };

            tracing::info!(
                target: "ah::sandbox::phases",
                phase = "command_end",
                elapsed_ms = phase_clock.elapsed().as_millis() as u64,
                success = exec_result.is_ok(),
                "Command execution finished"
            );

            let cgroup_cleanup = record_after_cleanup(
                || sandbox.stop().context("mandatory sandbox cgroup cleanup failed"),
                command_status_file.as_deref().zip(command_status),
            );

            if let Err(err) = sandbox.cleanup().await {
                tracing::warn!(error = %ErrorChain(&err), "Sandbox filesystem cleanup encountered an error");
            }

            let outcome = combine_sandbox_execution_and_cgroup_cleanup(
                exec_result.context("Failed to execute command inside sandbox"),
                cgroup_cleanup,
            )
            .map(|_| {
                tracing::info!("Sandbox command completed successfully");
            });

            let workspace_cleanup = prepared_workspace.cleanup_after_session(&workspace_path).await;

            tracing::info!(
                target: "ah::sandbox::phases",
                phase = "cleanup_done",
                elapsed_ms = phase_clock.elapsed().as_millis() as u64,
                "Sandbox cleanup completed"
            );

            combine_sandbox_execution_and_workspace_cleanup(outcome, workspace_cleanup)
        };

        #[cfg(target_os = "macos")]
        let result: Result<()> = {
            let exec_dir = prepared_workspace.exec_path.clone();
            let is_agentharborfs_interpose = provider_kind == SnapshotProviderKind::AgentHarborFs
                && matches!(
                    fs_snapshots,
                    FsSnapshotsType::AgentHarborFsInterpose | FsSnapshotsType::AgentHarborFs
                );
            let process_workdir = if is_agentharborfs_interpose {
                launch_path.clone()
            } else {
                exec_dir.join(launch_path.strip_prefix(&workspace_path)?)
            };
            ah_core::child_working_dir::set_child_pwd_env_var(&mut env_vars, &process_workdir);
            std::env::set_var(ah_core::child_working_dir::PWD_ENV, &process_workdir);
            let mut launcher_mounts = mount_rw.to_vec();
            let tools_dir = discover_sandbox_tools_dir();
            let original_path = std::env::var("PATH").unwrap_or_default();
            command =
                rewrite_command_with_sandbox_tools(command, tools_dir.as_deref(), &original_path);

            // Determine which macOS sandbox approach to use:
            // - "1" (default): Approach 1 - Interpose with Chroot (requires root daemon)
            // - "2": Approach 2 - Seatbelt + FD Forwarding without chroot (no root required)
            //
            // Approach 2 is recommended when chroot is problematic (e.g., AMFI restrictions
            // on macOS 15+). It provides isolation via Seatbelt policies with a read-only
            // baseline of the host filesystem and explicit write/exec/socket allowlists.
            let sandbox_approach =
                std::env::var("AH_MACOS_SANDBOX_APPROACH").unwrap_or_else(|_| "2".to_string());
            let use_approach_2 = sandbox_approach == "2";

            if use_approach_2 {
                tracing::info!("Using macOS sandbox Approach 2 (Seatbelt without chroot)");
            }

            // Prefer running commands from the prepared workspace. AgentHarborFS
            // interpose is the exception: `exec_dir` is the HostFs upper-layer
            // backstore, while lower files are visible through the shim at the
            // original workspace path. Tools that call getcwd(3), such as make,
            // must therefore start in the logical workspace path.
            let mut chroot_workdir: Option<PathBuf> = Some(process_workdir.clone());
            // The daemon (running as root) can chroot even when the CLI is
            // unprivileged. Track a daemon chroot separately from the local
            // launcher so fallback execution can still succeed without chroot.
            // For Approach 2, we never use chroot.
            let mut daemon_chroot_root: Option<PathBuf> = None;
            let mut launcher_chroot_root: Option<PathBuf> = None;
            let mut extra_rw: Vec<PathBuf> = Vec::new();
            if is_agentharborfs_interpose {
                extra_rw.push(exec_dir.clone());
                if let Ok(canonical_exec_dir) = exec_dir.canonicalize() {
                    if canonical_exec_dir != exec_dir {
                        extra_rw.push(canonical_exec_dir);
                    }
                }
            }
            let mut unix_socket_allow: Vec<PathBuf> = Vec::new();
            let socket_parent = std::env::var("AGENTHARBORFS_INTERPOSE_SOCKET")
                .ok()
                .and_then(|p| PathBuf::from(p).parent().map(PathBuf::from));
            if let Some(dir) = tools_dir.as_ref() {
                let bin = dir.join("bin");
                if let Some(bin_str) = bin.to_str() {
                    // Prepend tools bin to PATH for the sandboxed process
                    let new_path = if original_path.is_empty() {
                        bin_str.to_string()
                    } else {
                        format!("{}:{}", bin_str, original_path)
                    };
                    std::env::set_var("PATH", &new_path);
                    // Ensure exec is allowed for tools dir
                    launcher_mounts.push(bin.clone());
                }
                // Export for child processes to discover
                std::env::set_var("AH_SANDBOX_TOOLS_DIR", dir);

                // Approach 1: Prepare a chroot that keeps the AgentHarborFS runtime and socket
                // reachable while ensuring SIP-safe binaries are used from process start.
                // Approach 2 skips chroot preparation entirely and relies on Seatbelt policies.
                if !use_approach_2 {
                    // Use a dedicated temp directory for chroot artifacts to avoid polluting
                    // the workspace (especially important when running from source tree).
                    let chroot_staging_dir = std::env::var("AH_SANDBOX_CHROOT_STAGING")
                        .map(PathBuf::from)
                        // Keep this stable across the user CLI and the root
                        // LaunchDaemon; their TMPDIR values differ on macOS.
                        .unwrap_or_else(|_| default_macos_chroot_staging_dir());

                    let mut candidate_root = process_workdir.clone();
                    if let Some(parent) = socket_parent.as_ref() {
                        candidate_root = common_prefix_path(&candidate_root, parent);
                    }

                    if candidate_root != Path::new("/") {
                        // Create chroot structure in staging directory instead of polluting workspace
                        let staging_root =
                            chroot_staging_dir.join(format!("sandbox-{}", std::process::id()));
                        let _ = std::fs::create_dir_all(&staging_root);

                        // 1) Copy sandbox-tools/bin into the chroot.
                        // We must copy (not symlink) because absolute symlinks like
                        // /nix/store/.../sandbox-tools/bin cannot be resolved after chroot().
                        let branch_bin = staging_root.join("bin");
                        if !branch_bin.exists() {
                            if let Err(err) = copy_dir_to_chroot(&bin, &branch_bin) {
                                tracing::warn!(
                                    src = %bin.display(),
                                    dst = %branch_bin.display(),
                                    error = %ErrorChain(&err),
                                    "Failed to copy sandbox-tools bin into chroot"
                                );
                            }
                        }
                        let branch_usr = staging_root.join("usr");
                        let branch_usr_bin = branch_usr.join("bin");
                        if !branch_usr_bin.exists() {
                            std::fs::create_dir_all(&branch_usr).ok();
                            let _ = symlink("../bin", &branch_usr_bin);
                        }

                        // 2) mirror the absolute working path inside the chroot so absolute host paths resolve.
                        if let Ok(abs_workdir) = process_workdir.canonicalize() {
                            if let Err(err) = mirror_absolute_path(&staging_root, &abs_workdir) {
                                tracing::warn!(error = %ErrorChain(&err), "Failed to mirror absolute workdir path inside chroot");
                            }
                        }

                        // 3) mirror the original candidate_root (workspace) inside staging
                        if let Ok(abs_workspace) = candidate_root.canonicalize() {
                            if let Err(err) = mirror_absolute_path(&staging_root, &abs_workspace) {
                                tracing::warn!(error = %ErrorChain(&err), "Failed to mirror workspace path inside chroot staging");
                            }
                        }

                        // 4) mirror the interpose socket path into chroot
                        if let Ok(socket_path_str) = std::env::var("AGENTHARBORFS_INTERPOSE_SOCKET")
                        {
                            let socket_path = PathBuf::from(&socket_path_str);
                            // Resolve any symlinks to get the actual socket location
                            if let Ok(canonical_socket) = socket_path.canonicalize() {
                                if let Err(err) =
                                    mirror_absolute_path(&staging_root, &canonical_socket)
                                {
                                    tracing::warn!(
                                        socket = %canonical_socket.display(),
                                        error = %ErrorChain(&err),
                                        "Failed to mirror interpose socket path inside chroot"
                                    );
                                } else {
                                    tracing::debug!(
                                        socket = %canonical_socket.display(),
                                        "Mirrored interpose socket into chroot"
                                    );
                                }
                            }
                        }

                        // Provide /tmp within the chroot to keep common tools working.
                        let _ = std::fs::create_dir_all(staging_root.join("tmp"));
                        let branch_private_tmp = staging_root.join("private").join("tmp");
                        if !branch_private_tmp.exists() {
                            if let Some(parent) = branch_private_tmp.parent() {
                                let _ = std::fs::create_dir_all(parent);
                            }
                            let _ = symlink("../tmp", &branch_private_tmp);
                        }

                        // On macOS, /var is a symlink to /private/var. Mirror this structure.
                        let branch_var = staging_root.join("var");
                        if !branch_var.exists() {
                            let _ = symlink("private/var", &branch_var);
                        }

                        // Use staging_root as chroot, with workdir pointing to the mirrored workdir location.
                        chroot_workdir = process_workdir
                            .canonicalize()
                            .ok()
                            .map(|abs| Path::new("/").join(abs.strip_prefix("/").unwrap_or(&abs)));
                        daemon_chroot_root = Some(staging_root.clone());

                        tracing::debug!(
                            staging_root = %staging_root.display(),
                            chroot_workdir = ?chroot_workdir,
                            "Using chroot staging directory"
                        );

                        if unsafe { libc::geteuid() } == 0 {
                            launcher_chroot_root = daemon_chroot_root.clone();
                        } else {
                            tracing::info!(
                                "Skipping local chroot: process not running as root; daemon will chroot on our behalf"
                            );
                        }
                    }
                }
            }

            // If chroot is enabled, rewrite command paths from full Nix store paths to /bin/<binary>
            // since the chroot contains a copy of sandbox-tools/bin at /bin.
            if daemon_chroot_root.is_some() {
                command = rewrite_command_for_chroot(command, tools_dir.as_deref());
            }

            // The session's notification drain endpoints, hosted HERE — outside
            // the Seatbelt profile — as the Linux arm hosts them
            // (`specs/Agent-Notification-Channel.md` § "Who hosts it"). The
            // approach 2 profile hides the daemon database (SDS1, below), so
            // for a session declared with `--session-id` these sockets are the
            // only route its hook, its Active Proxy note, its own monitor and
            // its TUI injection have to its queue. This process waits for the
            // command as its stand-in (`launch_locally`), so the endpoints
            // live exactly as long as the workload. Bound before the private
            // temporary directory replaces `TMPDIR`, so the sockets are not
            // placed inside the workload's own temporary directory (their
            // directories are carried in read-only below). Approach 1 binds
            // none: its daemon `chroot`s the workload away from every host
            // socket, and its profile does not hide the database, so the
            // readers keep the database route there.
            let notification_drain_endpoints = if use_approach_2 {
                bind_sandbox_drain_endpoints(
                    workload_session_id.as_deref(),
                    notification_drain_org.as_deref(),
                    notification_drain_database.as_deref(),
                )
            } else {
                Vec::new()
            };
            let drain_handoff = sandbox_drain_handoff_env(
                workload_session_id.as_deref(),
                &notification_drain_endpoints,
            );
            // `env_vars` is what a daemon launch hands the workload; the local
            // launcher's command inherits this process's environment.
            drain_handoff.apply_to(&mut env_vars);
            drain_handoff.apply_to_process();
            // Each socket is admitted by its exact path (as given and as
            // Seatbelt resolves it), and its private directory is carried in
            // read-only, so the workload can connect but cannot unlink the
            // socket and bind a listener of its own in its place.
            let mut endpoint_dirs_read_only: Vec<PathBuf> = Vec::new();
            for endpoint in &notification_drain_endpoints {
                for form in seatbelt_path_forms(endpoint.socket_path()) {
                    if !unix_socket_allow.contains(&form) {
                        unix_socket_allow.push(form);
                    }
                }
                for form in seatbelt_path_forms(endpoint.socket_dir()) {
                    if !endpoint_dirs_read_only.contains(&form) {
                        endpoint_dirs_read_only.push(form);
                    }
                }
            }

            // MACSB-AREQ1 (specs/Sandboxing/Local-Sandboxing-on-macOS.md):
            // every launch, under either approach, gets a private temporary
            // directory, removed when the command ends (the local launcher
            // then runs the command as its stand-in). Decided after the
            // chroot, because a chroot sees only what its root holds: there
            // the directory is made inside the launch's own chroot root
            // (`launch_private_temp_dir`), and the workload is told the path
            // it has inside the chroot.
            let launch_tmp = launch_private_temp_dir(daemon_chroot_root.as_deref())
                .context("failed to create the sandbox's private temporary directory")?;
            extra_rw.extend(launch_tmp.profile_paths());
            let daemon_tmp_value =
                launch_tmp.value_for(daemon_chroot_root.is_some() && macos_daemon_applies_chroot());
            // This process's own environment is what the local launcher hands
            // the workload, but this process keeps running on the host's
            // paths until then (the daemon launch's session socket is made
            // under its `TMPDIR`), so it holds the host path, and a local
            // launch that `chroot`s (the CLI running as root) switches it to
            // the path inside the chroot just before it starts
            // (`set_temp_dir_env`).
            let host_tmp_value = launch_tmp.value_for(false);
            let local_tmp_value = launch_tmp.value_for(launcher_chroot_root.is_some());
            for key in ah_core::launch_temp_dir::TEMP_DIR_ENV_VARS {
                // `env_vars` is what the daemon launch hands the workload.
                env_vars.retain(|(k, _)| k != key);
                env_vars.push((key.to_string(), daemon_tmp_value.clone()));
            }
            set_temp_dir_env(&host_tmp_value);
            let private_tmp = launch_tmp.dir;

            let chroot_env_value = daemon_chroot_root
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|| "disabled".to_string());
            env_vars.retain(|(k, _)| k != "AH_SANDBOX_CHROOT_ROOT");
            env_vars.push(("AH_SANDBOX_CHROOT_ROOT".into(), chroot_env_value.clone()));
            std::env::set_var("AH_SANDBOX_CHROOT_ROOT", &chroot_env_value);

            // Use the actual daemon socket path directly instead of creating a workspace-local
            // symlink. macOS has a 104-character limit on Unix domain socket paths, and
            // workspace-local paths like `.agentharborfs-runtime/agentharborfs.sock` often exceed this limit.
            // The actual socket (e.g., in /var/folders/...) is typically short enough.
            let hinted_runtime = workspace_path.join(".agentharborfs-runtime");
            let _ = std::fs::create_dir_all(&hinted_runtime);

            // Log the actual socket path being used (no symlink needed)
            if let Ok(existing_sock) = std::env::var("AGENTHARBORFS_INTERPOSE_SOCKET") {
                tracing::info!(
                    socket = %existing_sock,
                    socket_len = existing_sock.len(),
                    "Using actual AgentHarborFS socket path directly (no symlink, avoids 104-char limit)"
                );
            } else {
                tracing::debug!("AGENTHARBORFS_INTERPOSE_SOCKET not set");
            }

            // Allow shim to talk to interpose socket/runtime
            let mut record_socket_path = |socket: &Path| {
                if let Some(parent) = socket.parent() {
                    extra_rw.push(parent.to_path_buf());
                }
                extra_rw.push(socket.to_path_buf());
                unix_socket_allow.push(socket.to_path_buf());

                // Seatbelt resolves symlinks, so also allow the canonical target to
                // avoid AF_UNIX connect denials when we point a workspace-local
                // stub at the real daemon socket.
                if let Ok(target) = socket.read_link().or_else(|_| socket.canonicalize()) {
                    if target != *socket {
                        if let Some(parent) = target.parent() {
                            extra_rw.push(parent.to_path_buf());
                        }
                        extra_rw.push(target.clone());
                        unix_socket_allow.push(target);
                    }
                }
            };

            if let Ok(socket_path) = std::env::var("AGENTHARBORFS_INTERPOSE_SOCKET") {
                record_socket_path(&PathBuf::from(socket_path));
            }
            if let Ok(runtime_dir) = std::env::var("AGENTHARBORFS_INTERPOSE_RUNTIME_DIR") {
                extra_rw.push(PathBuf::from(runtime_dir));
            }

            // Sync env_vars with any late-bound AgentHarborFS variables so the child sees them.
            for key in [
                "AGENTHARBORFS_INTERPOSE_SOCKET",
                "AGENTHARBORFS_INTERPOSE_RUNTIME_DIR",
                "AGENTHARBORFS_BRANCH_ID",
            ] {
                if let Ok(val) = std::env::var(key) {
                    env_vars.retain(|(k, _)| k != key);
                    env_vars.push((key.to_string(), val));
                }
            }

            // Final guard: ensure interpose runtime dir is present even if earlier steps were skipped.
            // Note: We do NOT override AGENTHARBORFS_INTERPOSE_SOCKET here because the actual daemon
            // socket path is already set by the harness and must be preserved. Using a workspace-
            // local path would exceed macOS's 104-character Unix socket path limit.
            if std::env::var("AGENTHARBORFS_INTERPOSE_RUNTIME_DIR").is_err() {
                std::env::set_var("AGENTHARBORFS_INTERPOSE_RUNTIME_DIR", &hinted_runtime);
                env_vars.retain(|(k, _)| k != "AGENTHARBORFS_INTERPOSE_RUNTIME_DIR");
                env_vars.push((
                    "AGENTHARBORFS_INTERPOSE_RUNTIME_DIR".into(),
                    hinted_runtime.to_string_lossy().into_owned(),
                ));
            }
            // Note: AGENTHARBORFS_INTERPOSE_SOCKET is already added to unix_socket_allow via
            // record_socket_path() above, no need to add it again here.

            // Default daemon control socket for macOS interpose if not provided:
            // the one the daemon binds for this build.
            if let Some(default_socket) = interpose_snapshots_daemon_socket_to_pin(
                std::env::var_os("AH_FS_SNAPSHOTS_DAEMON_SOCKET").as_deref(),
                std::env::var_os("HOME").as_deref(),
            ) {
                std::env::set_var("AH_FS_SNAPSHOTS_DAEMON_SOCKET", &default_socket);
                env_vars.retain(|(k, _)| k != "AH_FS_SNAPSHOTS_DAEMON_SOCKET");
                env_vars.push((
                    "AH_FS_SNAPSHOTS_DAEMON_SOCKET".into(),
                    default_socket.to_string_lossy().into_owned(),
                ));
            }

            // Collect all shims to inject via DYLD_INSERT_LIBRARIES.
            // Multiple shims are colon-separated (just like LD_PRELOAD on Linux).
            let mut shims_to_inject: Vec<String> = Vec::new();

            // Command trace shim: enables syscall tracing for the sandboxed process.
            // This is used for recording command execution for audit/debugging.
            if let Some(cmdtrace_shim) = find_command_trace_shim() {
                shims_to_inject.push(cmdtrace_shim.to_string_lossy().into_owned());
                tracing::debug!(shim = %cmdtrace_shim.display(), "Found command trace shim");
            }

            // For AgentHarborFS interpose, ensure the shim is injected so file I/O
            // is redirected to the AgentHarborFS daemon branch. The harness already
            // sets AGENTHARBORFS_INTERPOSE_SOCKET and AGENTHARBORFS_BRANCH_ID; we add the
            // dylib injection here.
            if provider_kind == SnapshotProviderKind::AgentHarborFs {
                if let Some(agentharborfs_shim) = find_agentharborfs_interpose_shim() {
                    shims_to_inject.push(agentharborfs_shim.to_string_lossy().into_owned());
                    tracing::debug!(shim = %agentharborfs_shim.display(), "Found AgentHarborFS interpose shim");
                } else {
                    tracing::warn!(
                        "AgentHarborFS interpose shim not found; file I/O interposition disabled"
                    );
                }
                env_vars.push(("AGENTHARBORFS_INTERPOSE_ENABLED".into(), "1".into()));
                std::env::set_var("AGENTHARBORFS_INTERPOSE_ENABLED", "1");
            }

            // Merge with any existing DYLD_INSERT_LIBRARIES from the environment
            let existing_dyld = std::env::var("DYLD_INSERT_LIBRARIES").unwrap_or_default();
            for entry in existing_dyld.split(':').filter(|s| !s.is_empty()) {
                if !shims_to_inject.iter().any(|s| s == entry) {
                    shims_to_inject.push(entry.to_string());
                }
            }

            // Set DYLD_INSERT_LIBRARIES with all collected shims
            if !shims_to_inject.is_empty() {
                let merged_dyld = shims_to_inject.join(":");
                env_vars.retain(|(k, _)| k != "DYLD_INSERT_LIBRARIES");
                env_vars.push(("DYLD_INSERT_LIBRARIES".into(), merged_dyld.clone()));
                std::env::set_var("DYLD_INSERT_LIBRARIES", &merged_dyld);
                tracing::info!(dyld_insert_libraries = %merged_dyld, "Configured shim injection");
            }

            tracing::info!(
                agentharborfs_socket_env = ?std::env::var("AGENTHARBORFS_INTERPOSE_SOCKET"),
                agentharborfs_runtime_env = ?std::env::var("AGENTHARBORFS_INTERPOSE_RUNTIME_DIR"),
                agentharborfs_branch_env = ?std::env::var("AGENTHARBORFS_BRANCH_ID"),
                dyld_env = ?std::env::var("DYLD_INSERT_LIBRARIES"),
                "mac sandbox env before launch"
            );

            tracing::info!(
                workspace_path = %process_workdir.display(),
                command = ?command,
                allow_network = allow_network,
                "Running command inside macOS sandbox workspace"
            );

            let command_for_daemon = command.clone();
            let daemon_chroot_root_clone = daemon_chroot_root.clone();

            // Build extra exec allowlist from shim library directories.
            // This is needed because shim libraries (loaded via DYLD_INSERT_LIBRARIES)
            // need to be in the sandbox exec allowlist for the dynamic linker to load them.
            // In dev environments, shims are in target/debug/deps which isn't a standard path.
            let mut extra_exec_allowlist: Vec<PathBuf> = Vec::new();
            for shim_path_str in &shims_to_inject {
                let shim_path = PathBuf::from(shim_path_str);
                if let Some(parent) = shim_path.parent() {
                    // Canonicalize to resolve symlinks (e.g., deps -> target/debug/deps)
                    let canonical = parent.canonicalize().unwrap_or_else(|_| parent.to_path_buf());
                    if !extra_exec_allowlist.contains(&canonical) {
                        tracing::debug!(
                            "Adding shim directory to exec allowlist: {}",
                            canonical.display()
                        );
                        extra_exec_allowlist.push(canonical);
                    }
                }
            }

            let launcher_workdir = if use_approach_2 {
                Some(process_workdir.as_path())
            } else {
                chroot_workdir.as_deref().or(Some(process_workdir.as_path()))
            };
            let launcher_config = configure_macos_launcher(
                command,
                allow_network,
                launcher_workdir,
                daemon_chroot_root.as_deref(),
                &launcher_mounts,
                mmap_exec_policy_launcher,
                &mmap_exec_allowlist,
                &extra_rw,
                &unix_socket_allow,
                &extra_exec_allowlist,
            );

            let mut launcher_config = launcher_config;
            if let Some(dir) = tools_dir {
                if let Some(bin_str) = dir.join("bin").to_str() {
                    launcher_config = launcher_config.allow_exec(bin_str);
                }
                if let Some(root) = daemon_chroot_root.as_ref() {
                    launcher_config = launcher_config.root(root.to_string_lossy().to_string());
                }
            }

            // Approach 2 (Seatbelt without chroot): Add deny rules for sensitive directories.
            // These deny rules override the allow_read("/") rule that provides read-only baseline.
            // Sensitive directories include: SSH keys, keychains, browser profiles, etc.
            if use_approach_2 {
                tracing::info!("Adding Approach 2 sensitive directory blacklist");
                // The credential directories under `HOME` and under the
                // account's own home when that is another directory (a
                // process started with a `HOME` of its own leaves the
                // account's home on disk), each in every form Seatbelt may
                // match (`seatbelt_hide_forms`: a link is denied at its
                // target too, within the limits of
                // `ah_domain_types::agent_harbor_state::resolve_hide_entry`).
                // The Keychains are denied by `configure_macos_launcher`
                // for every profile (SDS-AREQ16).
                let account_home = ah_domain_types::agent_harbor_state::account_home_for_launch()?;
                let homes = ah_domain_types::agent_harbor_state::homes_to_hide_in(
                    &|key| std::env::var_os(key),
                    account_home.as_deref(),
                );
                let mut keep = homes.clone();
                keep.push(process_workdir.to_path_buf());
                keep.push(PathBuf::from(&workspace_path));
                for home in &homes {
                    for rel in MACOS_SENSITIVE_HOME_PATHS {
                        for form in seatbelt_hide_forms(&home.join(rel), &keep)? {
                            launcher_config =
                                launcher_config.deny_read(form.to_string_lossy().into_owned());
                        }
                    }
                }
                // Agent Harbor's own state: daemon and CLI databases, key
                // files, recordings, the vault (`Sensitive-Data-Sources.md`
                // § "Session availability"), for both homes. Seatbelt denies
                // by rule, so paths created after launch (a new `-wal` file,
                // a new recording) are covered too. The session's own
                // read-write artifact directory inside `recordings/` is
                // re-allowed by the profile builder
                // (`ah_sandbox_macos::write_subpaths_reopened_after_denies`).
                for path in ah_domain_types::agent_harbor_state::host_agent_harbor_sensitive_paths()
                {
                    for form in seatbelt_hide_forms(&path, &keep)? {
                        launcher_config =
                            launcher_config.deny_read(form.to_string_lossy().into_owned());
                    }
                }
                for dir in &endpoint_dirs_read_only {
                    launcher_config =
                        launcher_config.deny_write(dir.to_string_lossy().into_owned());
                }
                // System-level sensitive paths
                launcher_config = launcher_config.deny_read("/private/var/db/dslocal");
                launcher_config = launcher_config.deny_read("/etc/sudoers");
                launcher_config = launcher_config.deny_read("/etc/sudoers.d");
                // SDS5: with the network allowed, Seatbelt would let the
                // sandbox reach every loopback port, including the daemon's
                // main REST port, whose routes other than the data endpoints
                // are unauthenticated. Deny that port; the token-only session
                // listener stays reachable (`specs/Sensitive-Data-Sources.md`
                // § "Daemon authentication as implemented").
                if allow_network {
                    match running_daemon_rest_port() {
                        Some(port) => {
                            tracing::info!(port, "denying the daemon's main REST port");
                            launcher_config = launcher_config.deny_loopback_tcp_port(port);
                        }
                        None => tracing::debug!(
                            "no running daemon advertises a REST port; nothing to deny"
                        ),
                    }
                }
            }

            // Fallback configuration must not attempt a chroot when the CLI is
            // unprivileged; otherwise the local launcher will fail after daemon
            // fallback. Keep the daemon configuration (with chroot) intact.
            let mut fallback_launcher_config = launcher_config.clone();
            if launcher_chroot_root.is_none() {
                fallback_launcher_config.root = None;
                fallback_launcher_config.workdir =
                    Some(process_workdir.to_string_lossy().into_owned());
            }

            // Approach 2 (Seatbelt without chroot): Use local launcher directly.
            // No daemon needed since no root privileges are required.
            // Approach 1 (chroot-based): Prefer daemon-launched trampoline (root) when available;
            // fall back to in-process launcher.
            tracing::info!(
                target: "ah::sandbox::phases",
                phase = "sandbox_ready",
                elapsed_ms = phase_clock.elapsed().as_millis() as u64,
                "macOS sandbox configured"
            );
            tracing::info!(
                target: "ah::sandbox::phases",
                phase = "command_start",
                elapsed_ms = phase_clock.elapsed().as_millis() as u64,
                "Executing command in sandbox"
            );
            // Every launch has a private temporary directory to remove after
            // the command (and a launch that owns a Git worktree removes that
            // too), so the local launcher runs the command as this process's
            // stand-in instead of `exec`ing it over this process.
            let outlives_command = true;
            let result = if use_approach_2 {
                tracing::info!("Approach 2: Using local launcher directly (no daemon needed)");
                set_temp_dir_env(&local_tmp_value);
                launch_locally(fallback_launcher_config, outlives_command).await
            } else {
                // The daemon answers the launch request once it has spawned
                // the workload, and reports the exit status over the session
                // socket when the workload ends. Only the answer is bounded
                // (`DAEMON_LAUNCH_ACCEPT_BOUND`), and the local launcher runs
                // the command only when the daemon provably started nothing
                // (`DaemonLaunchOutcome`): a workload that runs longer than
                // any bound must not be started a second time.
                let session_server = SessionServer::start()?;
                let session_socket_path = session_server.socket_path.clone();
                let request = build_macos_launch_request(
                    &command_for_daemon,
                    &env_vars,
                    chroot_workdir.as_deref(),
                    daemon_chroot_root_clone.as_deref(),
                    &launcher_config,
                    Some(&session_socket_path),
                );
                match request {
                    Ok(request) => {
                        let client =
                            DaemonClient::new().with_io_timeout(DAEMON_LAUNCH_ACCEPT_BOUND);
                        let local_tmp_value = &local_tmp_value;
                        run_daemon_launch_or_fall_back(
                            move || launch_via_daemon(&client, request, session_server),
                            move || async move {
                                set_temp_dir_env(local_tmp_value);
                                launch_locally(fallback_launcher_config, outlives_command).await
                            },
                        )
                        .await
                    }
                    Err(error) => {
                        tracing::warn!(
                            error = %ErrorChain(&error),
                            "Daemon launch request could not be built; falling back to local launcher"
                        );
                        set_temp_dir_env(&local_tmp_value);
                        launch_locally(fallback_launcher_config, outlives_command).await
                    }
                }
            };

            tracing::info!(
                target: "ah::sandbox::phases",
                phase = "command_end",
                elapsed_ms = phase_clock.elapsed().as_millis() as u64,
                success = result.is_ok(),
                "Command execution finished"
            );
            // The workload has ended: stop serving its endpoints and remove
            // their sockets and directories.
            drop(notification_drain_endpoints);
            {
                let path = private_tmp.path().to_path_buf();
                if let Err(error) = private_tmp.remove() {
                    tracing::warn!(
                        path = %path.display(),
                        error = %ErrorChain(&error),
                        "failed to remove the sandbox's private temporary directory"
                    );
                }
            }

            let workspace_cleanup = prepared_workspace.cleanup_after_session(&workspace_path).await;

            tracing::info!(
                target: "ah::sandbox::phases",
                phase = "cleanup_done",
                elapsed_ms = phase_clock.elapsed().as_millis() as u64,
                "Sandbox cleanup completed"
            );

            combine_sandbox_execution_and_workspace_cleanup(result, workspace_cleanup)
        };

        #[cfg(target_os = "windows")]
        let result: Result<()> = {
            let exec_dir = prepared_workspace.exec_path.clone();
            // WinFsp mode (`--fs-snapshots agentharborfs`, `agentharborfs-fuse`, or
            // `agentharborfs-winfsp`): install a per-process
            // device map on the suspended child that redirects the
            // workspace's drive letter (e.g. `D:`) to the AgentHarborFS branch
            // root in NT-object form, then launch the child with
            // cwd = workspace_path (the ORIGINAL host path like
            // `D:\ah\dev\agent-harbor`).  The kernel resolves the child's
            // I/O through the WinFsp overlay transparently — the child
            // sees its workspace at the same path it had outside the
            // sandbox, and every write routes through AgentHarborFS.  See
            // `specs/AgentHarborFS/AgentHarborFS-Per-process-FS-mounts.md`
            // for the architectural rationale.
            //
            // Interpose mode (`--fs-snapshots agentharborfs-interpose`) and
            // every non-AgentHarborFS provider keep the legacy
            // cwd-into-exec_dir behavior.  In interpose mode the shim's
            // hook coverage is the primary path-redirection mechanism;
            // the safety-net device map (see `build_interpose_safety_net`)
            // catches unhooked syscalls by routing the drive letter to
            // an unreachable target.
            //
            // Both `--fs-snapshots agentharborfs` (auto-select) and
            // `--fs-snapshots agentharborfs-fuse` / its documented
            // `agentharborfs-winfsp` alias resolve to the SAME WinFsp
            // kernel-overlay transport on this platform — see
            // `FsSnapshotsType::AgentHarborFsFuse`'s doc comment ("libfuse on
            // Linux, macFUSE on macOS, **WinFSP on Windows**") and the
            // `AgentHarborFsProvider` dispatch in `agent/workspace.rs`, which
            // hands both spellings to the same provider.  Gating the
            // device map on the `AgentHarborFs` spelling alone left the
            // `agentharborfs-winfsp`/`agentharborfs-fuse` spelling with NO device
            // map and a CWD pointing straight at the raw WinFsp backing
            // path (`<mount>\branches\<id>\<drive-relative-workspace>`).
            // A child launched there cannot resolve its own working
            // directory — Git-for-Windows' `getcwd()` fails with
            // "unable to get current working directory: No such file or
            // directory" — and nothing routes absolute host-path I/O
            // into the branch overlay.  That is the
            // `sandbox-agentharborfs-winfsp*` bench-nim regression: the
            // harness maps its `agentharborfs-winfsp` cell name onto
            // `--fs-snapshots agentharborfs-fuse`, so every WinFsp cell took
            // the un-redirected path and died at `git init` in the
            // first phase.  See
            // `specs/AgentHarborFS/AgentHarborFS-Per-process-FS-mounts.md`
            // § "Drive-Shaped Branch Layout", which specifies the device
            // map + original-host-path CWD as a property of the WinFsp
            // transport, not of any particular CLI spelling.
            //
            // `AgentHarborFsInterpose` is included as well, and that is a
            // deliberate change of the interpose safety net's *target*
            // (2026-07-30).  Rationale:
            //
            //   * The interpose safety net used to point the workspace's
            //     drive letter at `\Device\AgentHarborFsSafetyNet_<id>`, a
            //     device that intentionally does not exist.  While the
            //     per-process device map was inert (handles closed right
            //     after creation, so the object manager unlinked the
            //     `D:` name again — see `DeviceMapHandles`) that redirect
            //     silently did nothing.  `4746bd2ce` fixed the handle
            //     lifetime and thereby made it *live*, at which point the
            //     unreachable target took every path on the workspace's
            //     drive down with it — including the injected shim DLL
            //     itself (`D:\…\target\release\agentharborfs_interpose_shim.dll`),
            //     so the sandboxed child died at image load with
            //     `STATUS_DLL_NOT_FOUND` (0xC0000135) before a single
            //     hook could run.
            //   * A whole-drive unreachable redirect also contradicts the
            //     path-class contract: per
            //     `milestones/Sandboxing/Windows-Sandbox-Path-Class-Enforcement.milestones.org`
            //     M4 ("Ensure `ReadOnlyPassthrough` READS still succeed —
            //     the classifier decision must gate WRITES, not READS",
            //     line 151) and M5's verification requirement ("the
            //     device-map install must not break `rustc.exe` self-exec
            //     or `link.exe` system-lib access if the workspace drive
            //     isn't the system drive", line 180), out-of-workspace
            //     paths on the workspace's drive MUST stay readable.
            //   * Pointing the drive at the AgentHarborFS branch root instead
            //     satisfies both: the branch presents the drive-shaped
            //     layout (`<branch>\ah\dev\…`, see
            //     `specs/AgentHarborFS/AgentHarborFS-Per-process-FS-mounts.md`
            //     § "Drive-Shaped Branch Layout"), so non-workspace paths
            //     pass through to the host volume while the workspace
            //     subtree is CoW-isolated.  An unhooked syscall aimed at
            //     the workspace therefore lands in the session's own
            //     overlay — never on the host workspace — which is
            //     exactly the defense-in-depth property the safety net
            //     was introduced for, now with a target that actually
            //     resolves.
            //
            // The `InterposeSafetyNet` mechanism itself is retained (it is
            // still what `run_in_job_object_with_dlls_and_safety_net`
            // installs, and M4's
            // `e2e_windows_sandbox_interpose_safety_net_catches_hook_gap`
            // still pins it against an unused drive letter); only the
            // production choice of target for the *workspace's* drive
            // changes here.
            //
            // `AGENTHARBORFS_INTERPOSE_SAFETY_NET=0` still switches the device
            // map off for interpose sessions.  That override exists so the
            // leak tests can observe the shim's hook coverage *alone*
            // (`e2e_windows_sandbox_interpose_no_safety_net_still_isolates`);
            // honouring it here — not just in
            // `build_interpose_safety_net` — is what keeps that test's
            // power intact now that interpose uses the overlay target.
            let use_winfsp_overlay_redirect = provider_kind == SnapshotProviderKind::AgentHarborFs
                && match fs_snapshots {
                    FsSnapshotsType::AgentHarborFs | FsSnapshotsType::AgentHarborFsFuse => true,
                    FsSnapshotsType::AgentHarborFsInterpose => interpose_device_map_enabled(),
                    _ => false,
                };
            // Every AgentHarborFS sandbox mode on Windows — WinFsp overlay or
            // interpose — needs the shim/daemon plumbing and a CWD at the
            // logical host workspace path.
            let agentharborfs_windows_mode = provider_kind == SnapshotProviderKind::AgentHarborFs
                && matches!(
                    fs_snapshots,
                    FsSnapshotsType::AgentHarborFs
                        | FsSnapshotsType::AgentHarborFsFuse
                        | FsSnapshotsType::AgentHarborFsInterpose
                );
            let winfsp_overlay_map = if use_winfsp_overlay_redirect {
                // Gather every drive letter referenced by an explicit
                // policy entry so the device map covers each one — the
                // workspace drive is mandatory; additional drives
                // appear when carve-outs / overlays / blacklist entries
                // live elsewhere.  See task #39 and
                // `specs/Sandboxing/Local-Sandboxing-on-Windows.md`
                // §5.1.
                let mut policy_paths: Vec<PathBuf> = Vec::new();
                policy_paths.extend(effective_config.rw_paths.iter().map(PathBuf::from));
                policy_paths.extend(effective_config.overlay_paths.iter().map(PathBuf::from));
                policy_paths.extend(effective_config.blacklist_paths.iter().map(PathBuf::from));
                build_winfsp_overlay_device_map(
                    &workspace_path,
                    &exec_dir,
                    &cleanup_token,
                    &policy_paths,
                )
            } else {
                None
            };
            // For AgentHarborFS interpose, keep the child's CWD at the original
            // host `workspace_path` even though `exec_dir` is the branch's
            // physical location under the WinFsp mount. Two reasons:
            //   1. The shim's WORKDIR_ROOT is set from
            //      `AGENTHARBORFS_INTERPOSE_WORKDIR` to `workspace_path`. Every
            //      relative-to-CWD open in the child resolves to
            //      `<CWD>\<file>`; if CWD is `exec_dir`, the absolute path
            //      the shim sees on `NtCreateFile` is
            //      `\??\<branch>\...\<workspace_path>\<file>`, which does
            //      NOT begin with WORKDIR_ROOT — so the shim treats every
            //      workspace read as an out-of-scope passthrough and the
            //      daemon is never consulted. That's the exact
            //      "cat: file: No such file or directory" and "write
            //      leaked to WinFsp branch" symptoms this cluster surfaces.
            //   2. `workspace_path` is a real disk dir (the tempdir the
            //      test created), so `CreateProcess(..., lpCurrentDirectory)`
            //      succeeds unconditionally. Writes routed through the shim
            //      still land in the interpose daemon's backstore, not on
            //      the host workspace — that's the isolation invariant the
            //      shim's per-hook coverage enforces, defense-in-depth via
            //      the safety-net drive-letter redirect installed below.
            let use_workspace_cwd = winfsp_overlay_map.is_some() || agentharborfs_windows_mode;
            let sandbox_working_dir = if use_workspace_cwd {
                launch_path.clone()
            } else {
                exec_dir.join(launch_path.strip_prefix(&workspace_path)?)
            };

            tracing::info!(
                workspace_path = %sandbox_working_dir.display(),
                command = ?command,
                allow_network = allow_network,
                "Running command inside Windows Job Object sandbox"
            );

            tracing::info!(
                target: "ah::sandbox::phases",
                phase = "sandbox_ready",
                elapsed_ms = phase_clock.elapsed().as_millis() as u64,
                "Windows Job Object sandbox configured"
            );
            tracing::info!(
                target: "ah::sandbox::phases",
                phase = "command_start",
                elapsed_ms = phase_clock.elapsed().as_millis() as u64,
                "Executing command in sandbox"
            );

            // Collect the DLLs that Detours should inject into the
            // sandboxed child. On Windows, the env-var preload trick
            // (LD_PRELOAD / DYLD_INSERT_LIBRARIES) does NOT work — the
            // loader ignores those vars for native processes, and Cygwin
            // bash that DOES honor LD_PRELOAD parses `:` as a separator
            // and mis-loads Windows `D:\...` paths. The Windows-correct
            // mechanism is Detours-based DLL injection at CreateProcess
            // time, which `run_in_job_object_with_dlls` performs via
            // `DetourCreateProcessWithDllsW`.
            //
            // We inject the AgentHarborFS interpose shim whenever the
            // workspace was prepared by the AgentHarborFS provider — both
            // `--fs-snapshots agentharborfs` and `--fs-snapshots agentharborfs-interpose`
            // need the shim loaded so file ops issued by the child get
            // routed into the active AgentHarborFS branch overlay. Without
            // this, the sandboxed process talks straight to NTFS and
            // every write leaks to the host workspace.
            #[allow(unused_mut)]
            let mut interpose_dll_paths: Vec<std::path::PathBuf> = Vec::new();
            if agentharborfs_windows_mode {
                if let Some(shim) = find_agentharborfs_interpose_shim() {
                    tracing::info!(
                        target: "ah::sandbox::agentharborfs",
                        shim = %shim.display(),
                        "Injecting AgentHarborFS interpose shim via Detours"
                    );
                    interpose_dll_paths.push(shim);
                } else if fs_snapshots == FsSnapshotsType::AgentHarborFsInterpose {
                    // Per AgentHarborFS.md:127-134 ("Interpose Mode: Critical
                    // Requirements"), the shim is the ONLY thing preventing
                    // writes from leaking to the host in interpose mode.
                    // No shim → guaranteed isolation violation → fail loud.
                    let execution = Err(anyhow::anyhow!(
                        "AgentHarborFS interpose mode requires the shim DLL \
                         `agentharborfs_interpose_shim.dll`, which was not found in \
                         target/release or target/debug.\n\
                         Build it with: cargo build --release -p agentharborfs-interpose-shim"
                    ));
                    return combine_sandbox_execution_and_workspace_cleanup(
                        execution,
                        prepared_workspace.cleanup(&workspace_path).await,
                    );
                } else {
                    tracing::warn!(
                        "AgentHarborFS interpose shim not found; writes inside the \
                         sandbox will NOT be redirected to the AgentHarborFS branch — \
                         file isolation is effectively disabled. Build with: \
                         cargo build -p agentharborfs-interpose-shim"
                    );
                }
            }

            // ── Network isolation (spec §7.1 / §18) ──────────────────────
            //
            // `Local-Sandboxing-on-Windows.md` §3 makes the Detours-based
            // interpose DLL "the primary isolation mechanism for filesystem,
            // network, and process APIs", and §6 requires "no network
            // capability unless `--allow-network` is set". §7.1 restates it:
            // the session gets no network by default, and `--allow-network`
            // "enables outbound networking, still subject to policy".
            //
            // The kernel-enforced alternative in §18 (WFP filters keyed to a
            // per-session AppContainer SID) needs a privileged service —
            // `ah_sandbox_windows::wfp::WfpRuleSet::install` still returns
            // `NotImplemented` for exactly that reason — so the interpose
            // hooks in `ah-sandbox-interpose-shim/src/hooks_net.rs` are the
            // mechanism available to an unelevated `ah`. Those hooks
            // (`connect`, `WSAConnect`, `bind`, `sendto`, `getaddrinfo`,
            // `GetAddrInfoW`) are driven entirely by `AH_SANDBOX_NET_POLICY`.
            //
            // This DLL is injected for BOTH settings of `--allow-network`,
            // not just the isolating one: the policy has to be stated
            // explicitly. `SandboxConfig::from_env` deliberately defaults an
            // unset/unknown `AH_SANDBOX_NET_POLICY` to `loopback_only`, so a
            // sandbox that loads the shim without saying "allow" fails
            // closed.
            let sandbox_shim = find_sandbox_interpose_shim();

            // Launcher stubs (every `scoop` shim is a 32-bit `PE32`) cannot
            // take a 64-bit shim, and would then spawn the real program
            // unhooked. Start the stub's target directly so the whole tree
            // stays injectable. No-op when the program is not a stub.
            let mut command = command;
            if let Some((stub, target)) = resolve_unhookable_launcher_stub(&mut command) {
                tracing::info!(
                    target: "ah::sandbox::network",
                    stub = %stub,
                    resolved = %target,
                    "resolved launcher stub to its target so the interpose shim \
                     can be injected"
                );
            }

            // A shim on disk is not enough: it must be loadable into the
            // child. Windows refuses to load a DLL of a different bitness, and
            // the failure is SILENT — the child simply starts unhooked. Detect
            // that here so an unenforceable policy never masquerades as an
            // enforced one.
            if !allow_network {
                if let Some(reason) =
                    command.first().and_then(|program| sandbox_shim_injection_blocker(program))
                {
                    let execution = Err(anyhow::anyhow!(
                        "network isolation was requested (--allow-network false) but it \
                         cannot be enforced: {reason}\n\
                         Refusing to run: proceeding would claim an isolation property the \
                         sandbox does not enforce.\n\
                         Workarounds: run the real executable directly instead of a launcher \
                         stub, or pass --allow-network true to run without network isolation."
                    ));
                    return combine_sandbox_execution_and_workspace_cleanup(
                        execution,
                        prepared_workspace.cleanup(&workspace_path).await,
                    );
                }
            }

            match sandbox_shim {
                Some(shim) => {
                    tracing::info!(
                        target: "ah::sandbox::network",
                        shim = %shim.display(),
                        allow_network = allow_network,
                        "Injecting sandbox interpose shim via Detours for network policy"
                    );
                    interpose_dll_paths.push(shim);

                    // `AH_SANDBOX_OVERLAY_DRIVE` is what
                    // `SandboxConfig::from_env` keys "am I sandboxed?" on. An
                    // EMPTY value is the documented "sandbox without
                    // filesystem redirection" mode (see the shim's
                    // `initialize_sandbox_shim`): the path rewriter stays
                    // uninitialised — filesystem isolation on this path is
                    // owned by AgentHarborFS / the workspace provider — while the
                    // network and process hooks come up.
                    for key in [
                        "AH_SANDBOX_OVERLAY_DRIVE",
                        "AH_SANDBOX_NET_POLICY",
                        "AH_SANDBOX_SESSION_ID",
                    ] {
                        env_vars.retain(|(k, _)| !k.eq_ignore_ascii_case(key));
                    }
                    env_vars.push(("AH_SANDBOX_OVERLAY_DRIVE".to_string(), String::new()));
                    env_vars.push((
                        "AH_SANDBOX_NET_POLICY".to_string(),
                        if allow_network {
                            "allow_all"
                        } else {
                            "loopback_only"
                        }
                        .to_string(),
                    ));
                    env_vars.push(("AH_SANDBOX_SESSION_ID".to_string(), cleanup_token.clone()));
                }
                None if !allow_network => {
                    // Network isolation was REQUESTED and we cannot enforce
                    // it. Mirroring the AgentHarborFS "no shim → fail loud" rule
                    // above: silently running with the host's network would
                    // present an isolation guarantee the sandbox does not
                    // provide, which is a security hole, not a degraded mode.
                    let execution = Err(anyhow::anyhow!(
                        "network isolation was requested (--allow-network false) but the \
                         sandbox interpose shim `ah_sandbox_interpose_shim.dll` was not \
                         found in target/release or target/debug, so outbound network \
                         access CANNOT be blocked.\n\
                         Refusing to run: proceeding would claim an isolation property \
                         the sandbox does not enforce.\n\
                         Build it with: cargo build --release -p ah-sandbox-interpose-shim\n\
                         Or pass --allow-network true to run without network isolation."
                    ));
                    return combine_sandbox_execution_and_workspace_cleanup(
                        execution,
                        prepared_workspace.cleanup(&workspace_path).await,
                    );
                }
                None => {
                    // `--allow-network true`: nothing to enforce, so a
                    // missing shim is not fatal.
                    tracing::debug!(
                        target: "ah::sandbox::network",
                        "sandbox interpose shim not found; --allow-network is true so \
                         no network policy needs enforcing"
                    );
                }
            }

            let interpose_dll_refs: Vec<&std::path::Path> =
                interpose_dll_paths.iter().map(|p| p.as_path()).collect();

            // In interpose mode we additionally need a per-session
            // `agentharborfs-daemon` instance that the shim DLL can forward
            // hooked syscalls to.  The daemon owns the named pipe whose
            // path we hand to the child via `AGENTHARBORFS_INTERPOSE_PIPE`; the
            // shim's `init()` (crates/agentharborfs-interpose-shim/src/windows/mod.rs:53)
            // reads that var AND `AGENTHARBORFS_INTERPOSE_WORKDIR` to decide
            // which paths to interpose on.  Without these two env vars,
            // CONFIGURED stays false and every hook falls through via
            // `call_next!` — i.e. straight to NTFS and the host workspace,
            // which is exactly the leak the integration tests catch.
            //
            // The daemon is bound to this stack frame; on any error below
            // (including a sandbox child non-zero exit) the RAII Drop kills
            // it and removes its backstore.  This intentionally does NOT
            // fall back to running the sandbox without the daemon — that
            // would silently leak writes, violating
            // `AgentHarborFS.md`:127-134's no-passthrough invariant.
            let mut _interpose_daemon: Option<WindowsInterposeDaemon> = None;
            // Overlay-cache list forwarded to the interpose daemon (via
            // `--overlay-path` CLI args) and the shim
            // (`AGENTHARBORFS_INTERPOSE_OVERLAY` env var).  Both consumers
            // need the same absolute paths so `classify_path` in the
            // daemon returns `OverlayBackedCache` for exactly the
            // paths the shim reroutes through
            // `nt_fd_open_via_daemon`.  See
            // `milestones/Sandboxing/Windows-Sandbox-Path-Class-Enforcement.milestones.org`
            // M2.
            let overlay_paths_for_shim: Vec<String> = effective_config.overlay_paths.clone();
            // The interpose daemon + AGENTHARBORFS_INTERPOSE_* env vars must be
            // set up for BOTH `--fs-snapshots agentharborfs` and
            // `--fs-snapshots agentharborfs-interpose` whenever the workspace is
            // outside the AgentHarborFS mount (i.e. `workspace_path != exec_dir`).
            // On Windows the bind-mount approach Linux uses is not
            // available, so the shim DLL — which is unconditionally
            // injected above for both modes — is the only path-redirection
            // mechanism we have.  Without the env vars the shim's `init()`
            // bails out with CONFIGURED=false and every hook falls through
            // to NTFS (AgentHarborFS.md:127-134 no-passthrough invariant), which
            // is exactly the leak `windows_sandbox_agentharborfs_auto_does_not_leak_writes`
            // catches when only the AgentHarborFsInterpose branch was wired here.
            //
            // The condition is the **mode**, not the shape of `exec_path`.
            // It used to be `agentharborfs_windows_mode && workspace_path
            // != prepared_workspace.exec_path`, using "the workspace is
            // not where the child will run" as a proxy for "the shim has
            // to redirect". That proxy held only by accident: the Windows
            // provider always returned an `exec_path` inside the WinFsp
            // mount, so the inequality was always true. The moment
            // interpose mode stopped mounting a volume it did not need
            // and started returning the real workspace path
            // (`AgentHarborFsProvider::prepare_windows_interpose_workspace`),
            // the proxy went false, the daemon was never spawned, the
            // shim came up with `pipe=<unset> workdir=<unset>` and every
            // hook fell through to NTFS — caught immediately by
            // `e2e_windows_sandbox_interpose_no_safety_net_still_isolates`
            // as a write leaking to the host workspace.
            //
            // The real invariant is simpler and does not depend on path
            // shapes: on Windows the injected shim IS the redirection
            // mechanism for every AgentHarborFS transport, so every such
            // session needs the daemon and the `AGENTHARBORFS_INTERPOSE_*`
            // environment, full stop.
            let needs_interpose_plumbing = agentharborfs_windows_mode;
            // The session's TMP directory
            // (`specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 5.1 "The
            // session's temporary directory"): a workspace path, so that
            // what tools spool into `%TEMP%` (gcc's assembler intermediates,
            // e.g. `ccBmzHIe.s`) is written where the session may write and
            // not refused by the M4 outside-workspace write-deny. It is the
            // logical workspace path the child names through the shim — not
            // `exec_dir`, which the shim would treat as outside
            // `AGENTHARBORFS_INTERPOSE_WORKDIR`.
            //
            // It is a directory of the BRANCH, never of the host: the daemon
            // makes it in the branch before any process connects
            // (`--branch-dir`). Until 2026-10-09 it was made here in the host
            // workspace and removed after the child exited, so every host
            // process saw it for the session's whole life, a killed session
            // left it behind, and every session moved the host workspace
            // root's `LastWriteTime` / `ChangeTime` (§ 1 "Isolate the branch
            // from the host"; agent-harbor-pm
            // `issues/2026-10-09-a-session-makes-its-temporary-directory-in-the-host-workspace.md`).
            // In the branch it goes with the session's backstore, killed
            // session included, and there is nothing to clean up here.
            let session_tmp_dir = workspace_path.join(format!(".ah-tmp-{}", std::process::id()));
            if needs_interpose_plumbing {
                let daemon = match spawn_windows_interpose_daemon(
                    &workspace_path,
                    &cleanup_token,
                    &overlay_paths_for_shim,
                    &effective_config.blacklist_paths,
                    &effective_config.rw_paths,
                    std::slice::from_ref(&session_tmp_dir),
                ) {
                    Ok(d) => d,
                    Err(e) => {
                        let execution = Err(e.context(
                            "failed to launch agentharborfs-daemon for interpose mode \
                             - refusing to proceed because falling back to an \
                             unhooked syscall would leak writes to the host \
                             workspace (AgentHarborFS.md:127-134)",
                        ));
                        return combine_sandbox_execution_and_workspace_cleanup(
                            execution,
                            prepared_workspace.cleanup(&workspace_path).await,
                        );
                    }
                };
                let pipe_name = daemon.pipe_name.clone();
                let backstore_root = daemon.backstore_root.clone();
                let workdir_abs = match std::fs::canonicalize(&workspace_path) {
                    Ok(p) => p,
                    Err(_) => workspace_path.clone(),
                };

                // Strip `\\?\` prefix added by canonicalize — the shim's
                // `init()` strips it too but keeping the env-var clean
                // avoids surprises in logs and matches what
                // `crates/agentharborfs/src/modes/interpose.rs:694` emits.
                let workdir_str = workdir_abs.to_string_lossy().to_string();
                let workdir_clean =
                    workdir_str.strip_prefix(r"\\?\").unwrap_or(&workdir_str).to_string();

                // Captured BEFORE the `retain` below strips it: the
                // pass-through respelling is opt-in, so the operator's own
                // value is the only thing that can switch it on, and it is
                // also the ablation lever for the §5.10 measurements.  See the
                // push site further down.
                let inherited_passthrough_respell: Option<String> = env_vars
                    .iter()
                    .find(|(k, _)| k == "AGENTHARBORFS_INTERPOSE_PASSTHROUGH_RESPELL")
                    .map(|(_, v)| v.clone())
                    .or_else(|| std::env::var("AGENTHARBORFS_INTERPOSE_PASSTHROUGH_RESPELL").ok());

                // Insert (overriding any inherited values).
                env_vars.retain(|(k, _)| {
                    k != "AGENTHARBORFS_INTERPOSE_PIPE"
                        && k != "AGENTHARBORFS_INTERPOSE_WORKDIR"
                        && k != "AGENTHARBORFS_INTERPOSE_BACKSTORE"
                        && k != "AGENTHARBORFS_INTERPOSE_LOGICAL_CWD"
                        && k != "AGENTHARBORFS_INTERPOSE_FAIL_FAST"
                        && k != "AGENTHARBORFS_INTERPOSE_BLACKLIST"
                        && k != "AGENTHARBORFS_INTERPOSE_CARVEOUT"
                        && k != "AGENTHARBORFS_INTERPOSE_OVERLAY"
                        && k != "AGENTHARBORFS_INTERPOSE_PASSTHROUGH_RESPELL"
                });
                env_vars.push((
                    "AGENTHARBORFS_INTERPOSE_PIPE".to_string(),
                    pipe_name.clone(),
                ));
                env_vars.push((
                    "AGENTHARBORFS_INTERPOSE_WORKDIR".to_string(),
                    workdir_clean.clone(),
                ));
                // The shim names the path-mirrored upper, a subdirectory
                // of the daemon's backstore root beside its content blobs.
                env_vars.push((
                    "AGENTHARBORFS_INTERPOSE_BACKSTORE".to_string(),
                    agentharborfs_core::storage::path_mirrored_upper(&backstore_root)
                        .to_string_lossy()
                        .into_owned(),
                ));
                // Fail closed when the shim cannot reach the daemon — see
                // `crates/agentharborfs-interpose-shim/src/windows/mod.rs`
                // `ensure_connected`'s AGENTHARBORFS_INTERPOSE_FAIL_FAST branch.
                // Without this, a connect failure would log a warning and
                // every hook would then `call_next!` to NTFS.
                env_vars.push((
                    "AGENTHARBORFS_INTERPOSE_FAIL_FAST".to_string(),
                    "1".to_string(),
                ));

                // Milestone M3 (spec §5.2 row 5, `Blacklisted`): forward
                // the effective blacklist to the shim so its NT-API
                // hooks (`NtCreateFile` / `NtOpenFile` in
                // `crates/agentharborfs-interpose-shim/src/windows/nt_hooks.rs`)
                // can deny out-of-workspace reads before they reach real
                // NTFS.  Semicolon-separated (NOT colon) because Windows
                // drive letters use `:` — a colon separator would split
                // `C:\Users\...` into `C` + `\Users\...`.
                if !effective_config.blacklist_paths.is_empty() {
                    let joined = effective_config.blacklist_paths.join(";");
                    env_vars.push(("AGENTHARBORFS_INTERPOSE_BLACKLIST".to_string(), joined));
                }

                // Milestone M4 (spec §5.2 row 4, `WritableCarveout`):
                // forward the effective `--mount-rw` list to the shim
                // so its NT-API hooks EXEMPT those paths from the M4
                // outside-workspace write-deny.  Same semicolon-
                // separated encoding as the blacklist above (and for
                // the same reason — colons collide with drive letters).
                if !effective_config.rw_paths.is_empty() {
                    let joined = effective_config.rw_paths.join(";");
                    env_vars.push(("AGENTHARBORFS_INTERPOSE_CARVEOUT".to_string(), joined));
                }

                // Milestone M2 (spec §5.2 row 2, `OverlayBackedCache`):
                // forward the effective `--overlay` list to the shim
                // so its NT-API hooks REROUTE reads and writes to
                // those paths through the daemon.  The daemon has
                // already been spawned with matching `--overlay-path`
                // arguments so its `classify_path` returns
                // `OverlayBackedCache` for these paths; the shim's
                // `is_overlay_cache` predicate short-circuits the M4
                // write-deny AND the passthrough branch so overlay
                // opens always land in `nt_fd_open_via_daemon`.
                if !effective_config.overlay_paths.is_empty() {
                    let joined = effective_config.overlay_paths.join(";");
                    env_vars.push(("AGENTHARBORFS_INTERPOSE_OVERLAY".to_string(), joined));
                }

                // Spec §5.10 (`Local-Sandboxing-on-Windows.md`): let the shim
                // respell out-of-workspace pass-through paths so the kernel
                // resolves them without walking the per-process device map.
                //
                // **Opt-in, not default.** The variable must be explicitly
                // present and not an off-value. §5.10 records why: measured on
                // the `csources_v3` build, the respelling moves the wall clock
                // by at most ~6 % and by nothing at all in a contention-matched
                // micro-benchmark. The escape census (research log, 2026-09-23)
                // found why, and it is not that the traffic is invisible to
                // hooks: most of what the redirect taxed was the shim's OWN
                // classifier I/O — `canonicalize_for_daemon`'s
                // `GetLongPathNameW` walked the ancestors of every path it
                // classified, through the map, before the respelling ran —
                // and respelling only the final call left that walk in place.
                // That walk is gone since 2026-09-24 (the shim's
                // `windows/short_names.rs`), so the respelling is worth
                // re-measuring; until it has been, turning a mechanism on by
                // default for an effect inside the noise would be shipping on
                // a hypothesis.
                //
                // Two further gates, both about not leaking the permission
                // where it would be unsafe or meaningless:
                //
                //   * Interpose transport ONLY. In interpose mode "`subst` is
                //     NOT the primary isolation mechanism … the shim's hook
                //     coverage is" (§5.8, first paragraph), so bypassing the
                //     map for an already-classified read-only path costs no
                //     isolation. In the WinFsp transport the opposite holds —
                //     "here the device map **is** the isolation mechanism"
                //     (`AgentHarborFS-Per-process-FS-mounts.md`:186-196) — and
                //     the same shim DLL is injected there
                //     (`agentharborfs_windows_mode` above covers both modes).
                //   * A device map must actually be installed, or there is
                //     nothing to bypass. Leaving the variable off in that case
                //     keeps
                //     `e2e_windows_sandbox_interpose_no_safety_net_still_isolates`
                //     exercising the untouched pass-through path.
                let respell_allowed = fs_snapshots == FsSnapshotsType::AgentHarborFsInterpose
                    && interpose_device_map_enabled()
                    && inherited_passthrough_respell.is_some()
                    && !env_value_is_disabled(&inherited_passthrough_respell);
                env_vars.push((
                    "AGENTHARBORFS_INTERPOSE_PASSTHROUGH_RESPELL".to_string(),
                    if respell_allowed { "1" } else { "0" }.to_string(),
                ));

                // T8's per-file KBP fallback
                // (`AgentHarborFS-Core-Testing.md`:19,
                // `AgentHarborFS-Core.md:54`): when `fd_open` declines
                // forwarding for one file with `FORWARDING_UNAVAILABLE`,
                // the shim opens that file through the mounted
                // AgentHarborFS volume instead of failing.
                //
                // On Windows the shim reaches the mount by letting the
                // ORIGINAL path through to the unhooked API: with the
                // §5.8 device map installed, `D:\ws\big.bin` resolves via
                // `\??\D:` into the branch, i.e. into AgentHarborFS. With
                // the map absent, that same call reaches the HOST
                // workspace — a sandbox escape. So the permission is
                // handed over only when we actually installed the map for
                // the workspace's own drive, and we hand over the NT
                // target as well so the shim can *verify* the redirect is
                // live in its own process (`QueryDosDeviceW`) rather than
                // trusting this variable. See the shim's
                // `windows::kbp_fallback` module for the gate.
                if let Some(ref overlay) = winfsp_overlay_map {
                    // Same spelling rule `build_winfsp_overlay_device_map`
                    // uses to key the map, so the two cannot disagree about
                    // which drive the workspace is on. A disagreement would
                    // either withhold the permission from a session that
                    // has a map or — worse — hand it to one that does not.
                    if let Some(ws_drive) = workspace_drive_letter(&workspace_path) {
                        if let Some(redirect) =
                            overlay.drives.iter().find(|d| d.drive.eq_ignore_ascii_case(&ws_drive))
                        {
                            env_vars.push((
                                "AGENTHARBORFS_INTERPOSE_KBP_DRIVE".to_string(),
                                redirect.drive.clone(),
                            ));
                            env_vars.push((
                                "AGENTHARBORFS_INTERPOSE_KBP_DEVICE".to_string(),
                                redirect.overlay_target.clone(),
                            ));
                        }
                    }
                }

                tracing::info!(
                    target: "ah::sandbox::agentharborfs",
                    pipe = %pipe_name,
                    workdir = %workdir_clean,
                    backstore = %backstore_root.display(),
                    passthrough_respell = respell_allowed,
                    "Configured AGENTHARBORFS_INTERPOSE_PIPE / WORKDIR / BACKSTORE for sandbox child"
                );

                // Point TMP at the session's TMP directory, which the daemon
                // has made in its branch (it refuses to start otherwise).
                let tmp_value = session_tmp_dir.to_string_lossy().into_owned();
                for key in ["TMPDIR", "TEMP", "TMP"] {
                    env_vars.retain(|(k, _)| k != key);
                    env_vars.push((key.to_string(), tmp_value.clone()));
                }
                // With the § 5.8 map installed, a call that reaches the
                // workspace's drive without the shim resolves into the
                // mounted WinFsp branch (`exec_dir` is the workspace there),
                // not into the daemon's: give that branch the directory too,
                // so both views of the workspace hold it, as both did when it
                // was made on the host. Without a map `exec_dir` is the host
                // workspace itself, and nothing is made.
                if winfsp_overlay_map.is_some() && exec_dir != workspace_path {
                    if let Some(name) = session_tmp_dir.file_name() {
                        let mounted = exec_dir.join(name);
                        if let Err(err) = std::fs::create_dir(&mounted) {
                            if err.kind() != std::io::ErrorKind::AlreadyExists {
                                tracing::warn!(
                                    target: "ah::sandbox::agentharborfs",
                                    path = %mounted.display(),
                                    error = %ErrorChain(&err),
                                    "failed to make the session's TMP directory in the \
                                     mounted branch; only calls the shim serves will find it"
                                );
                            }
                        }
                    }
                }
                tracing::debug!(
                    target: "ah::sandbox::agentharborfs",
                    tmp = %tmp_value,
                    "Pointed TMPDIR/TEMP/TMP at the session's branch TMP directory"
                );

                _interpose_daemon = Some(daemon);
            }

            // Optional per-process device map installed on the child
            // before resume.  Two variants, and at most one is installed:
            //
            // - **Branch-overlay redirect** (active when
            //   `winfsp_overlay_map.is_some()`): redirects the workspace
            //   drive — and every other drive named by a policy entry —
            //   to the AgentHarborFS branch root.
            //
            //   In the **WinFsp transport** this redirect IS the isolation
            //   mechanism and the data path
            //   (`specs/AgentHarborFS/AgentHarborFS-Per-process-FS-mounts.md`:186-196,
            //   `specs/Sandboxing/Local-Sandboxing-on-Windows.md`:303);
            //   without it the child would see the WinFsp backing path as
            //   its CWD.
            //
            //   In the **interpose transport** it is defense in depth, NOT
            //   the mechanism — there the shim's hook coverage is
            //   (§5.8, first paragraph).  Interpose sessions install it
            //   too, at the same target, per the 2026-07-30 decision
            //   record in
            //   `milestones/Sandboxing/Windows-Sandbox-Path-Class-Enforcement.milestones.org`:182-224;
            //   see the long rationale on `use_winfsp_overlay_redirect`
            //   above.
            //
            // - **Interpose safety-net** (active only when the redirect
            //   above was NOT built): redirects the workspace drive to an
            //   unreachable NT target so unhooked syscalls fail closed.
            //   Superseded in production by the branch-overlay target for
            //   the reasons the decision record gives (an unreachable
            //   whole-drive target also severs `bash.exe`, its MSYS DLLs
            //   and the injected shim itself), and retained because
            //   `e2e_windows_sandbox_interpose_safety_net_catches_hook_gap`
            //   still pins the primitive against an *unused* drive letter,
            //   where a whole-drive redirect has no legitimate paths to
            //   sever.
            //
            // The two are mutually exclusive by construction — the `else`
            // on the `winfsp_overlay_map.is_none()` guard below — NOT
            // because the redirect is limited to the WinFsp-transport
            // spellings.  It is not: `use_winfsp_overlay_redirect` above
            // covers `AgentHarborFsInterpose` as well (gated only by
            // `interpose_device_map_enabled()`, i.e. on by default), so in
            // practice production interpose sessions take the FIRST branch
            // and the safety net is reached only when
            // `AGENTHARBORFS_INTERPOSE_SAFETY_NET` is off — in which case
            // `build_interpose_safety_net` also returns `None`.  The
            // previous wording here claimed the opposite and predates that
            // change; see `docs/AgentHarborFS-Overhead-Research-Log.md`
            // (2026-09-16, H1 assessment).
            let safety_net = if needs_interpose_plumbing && winfsp_overlay_map.is_none() {
                build_interpose_safety_net(&workspace_path, &cleanup_token)
            } else {
                None
            };
            if let Some(ref plan) = winfsp_overlay_map {
                let drives: Vec<String> = plan
                    .drives
                    .iter()
                    .map(|d| format!("{}→{}", d.drive, d.overlay_target))
                    .collect();
                tracing::info!(
                    target: "ah::sandbox::agentharborfs",
                    drives = ?drives,
                    sandbox_cwd = %sandbox_working_dir.display(),
                    "Installing AgentHarborFS WinFsp overlay device map (drive \
                     letters → branch root); child will see workspace at \
                     its original host path"
                );
            }
            if let Some(ref plan) = safety_net {
                tracing::info!(
                    target: "ah::sandbox::agentharborfs",
                    drive = %plan.drive,
                    target = %plan.unreachable_target,
                    "Installing AgentHarborFS interpose safety-net device map \
                     (defense-in-depth; shim hook coverage is the primary \
                     isolation mechanism)"
                );
            }

            // The agent-sandbox marker (SDS3, `specs/Encrypted-Chat-History-Database.md`
            // § "Who loads the daemon key"): a process in the sandbox never
            // tries to load the daemon key itself. Set last, so nothing
            // pushed above (or inherited into `env_vars` from the caller)
            // can unset it, mirroring the Linux setup helper's placement.
            env_vars.retain(|(k, _)| {
                !k.eq_ignore_ascii_case(ah_domain_types::agent_harbor_state::AGENT_SANDBOX_ENV)
            });
            env_vars.push((
                ah_domain_types::agent_harbor_state::AGENT_SANDBOX_ENV.to_string(),
                ah_domain_types::agent_harbor_state::AGENT_SANDBOX_ENV_VALUE.to_string(),
            ));

            let launch_outcome = if let Some(ref overlay) = winfsp_overlay_map {
                ah_sandbox_windows::run_in_job_object_with_dlls_and_winfsp_overlay(
                    &command,
                    &sandbox_working_dir,
                    &env_vars,
                    &interpose_dll_refs,
                    Some(overlay),
                )
            } else {
                ah_sandbox_windows::run_in_job_object_with_dlls_and_safety_net(
                    &command,
                    &sandbox_working_dir,
                    &env_vars,
                    &interpose_dll_refs,
                    safety_net.as_ref(),
                )
            };

            let exit_code = launch_outcome.map_err(|e| anyhow::anyhow!("{e}"))?;

            tracing::info!(
                target: "ah::sandbox::phases",
                phase = "command_end",
                elapsed_ms = phase_clock.elapsed().as_millis() as u64,
                success = exit_code == 0,
                "Command execution finished"
            );

            let workspace_cleanup = prepared_workspace.cleanup_after_session(&workspace_path).await;

            tracing::info!(
                target: "ah::sandbox::phases",
                phase = "cleanup_done",
                elapsed_ms = phase_clock.elapsed().as_millis() as u64,
                "Sandbox cleanup completed"
            );

            let execution = if exit_code == 0 {
                tracing::info!("Windows sandbox command completed successfully");
                Ok(())
            } else {
                Err(anyhow::anyhow!(
                    "Sandboxed command exited with code {}",
                    exit_code
                ))
            };
            combine_sandbox_execution_and_workspace_cleanup(execution, workspace_cleanup)
        };

        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
        let result: Result<()> = {
            let execution = Err(anyhow::anyhow!(
                "Sandbox functionality is only available on Linux, macOS, and Windows"
            ));
            combine_sandbox_execution_and_workspace_cleanup(
                execution,
                prepared_workspace.cleanup(&workspace_path).await,
            )
        };

        result
    }
}

/// Convert FsSnapshotsType to internal FsProviderArg
fn convert_fs_snapshots_type(fs_snapshots: FsSnapshotsType) -> FsProviderArg {
    match fs_snapshots {
        FsSnapshotsType::Auto => FsProviderArg::Auto,
        FsSnapshotsType::AgentHarborFs => FsProviderArg::AgentHarborFs,
        FsSnapshotsType::AgentHarborFsFuse => FsProviderArg::AgentHarborFsFuse,
        FsSnapshotsType::AgentHarborFsInterpose => FsProviderArg::AgentHarborFsInterpose,
        FsSnapshotsType::AgentHarborFsFskit => FsProviderArg::AgentHarborFsFskit,
        FsSnapshotsType::Git => FsProviderArg::Git,
        FsSnapshotsType::Zfs => FsProviderArg::Zfs,
        FsSnapshotsType::Btrfs => FsProviderArg::Btrfs,
        FsSnapshotsType::Disable => FsProviderArg::Disable,
    }
}

/// Prepare a writable workspace using FS snapshots with fallback logic
///
/// # Arguments
/// * `workspace_path` - The path to the workspace directory
/// * `fs_snapshots` - The filesystem snapshot provider type to use
/// * `agentharborfs_socket` - Optional path to an existing AgentHarborFS daemon socket
/// * `branch_id` - Optional branch ID to reuse instead of creating a new branch
pub async fn prepare_workspace_with_fallback(
    workspace_path: &std::path::Path,
    fs_snapshots: FsSnapshotsType,
    agentharborfs_socket: Option<&std::path::Path>,
    branch_id: Option<&str>,
) -> Result<PreparedWorkspace> {
    Ok(prepare_workspace_with_fallback_owned(
        workspace_path,
        fs_snapshots,
        agentharborfs_socket,
        branch_id,
        None,
        None,
    )
    .await?
    .into_workspace())
}

#[cfg(feature = "zfs")]
async fn prepare_durable_zfs_workspace(
    workspace_path: &Path,
    mode: WorkingCopyMode,
    existing_branch: Option<&str>,
) -> Result<SandboxPreparedWorkspace> {
    if existing_branch.is_some() {
        anyhow::bail!(
            "an existing ZFS branch must be entered through `ah branch create --exec` or \
             `ah branch exec`/`ah branch enter` (which export `AH_BRANCH_PATH`); \
             refusing an untracked nested clone"
        );
    }
    let branch_id = crate::agent::branch::new_branch_owner_id();
    let db = crate::agent::branch::open_branch_intent_db().await?;
    let store = ah_local_db::ResourceIntentStore::new(db.pool());
    let prepared = crate::agent::workspace::WorkspacePrepareArgs {
        working_copy: mode,
        fs_snapshots: FsSnapshotsType::Zfs,
        cwd: Some(workspace_path.to_path_buf()),
        from_snapshot: None,
        json: false,
        task_id: None,
        base_branch: None,
    }
    .prepare_with_zfs_intent(&branch_id, &store)
    .await?;
    let output = prepared.output;
    let cleanup_token = output
        .cleanup_token
        .ok_or_else(|| anyhow::anyhow!("durable ZFS preparation returned no cleanup token"))?;
    if let Err(error) = crate::agent::workspace::spawn_workspace_owner_heartbeat(
        &branch_id,
        std::process::id(),
        Some((&cleanup_token, &output.exec_path)),
    )
    .await
    {
        let cleanup_result = (crate::agent::workspace::WorkspaceCleanupArgs {
            cleanup_token: cleanup_token.clone(),
            exec_path: output.exec_path.clone(),
        })
        .run(None)
        .await;
        return Err(match cleanup_result {
            Ok(()) => error.context("sandbox ZFS heartbeat handoff failed; workspace cleaned up"),
            Err(cleanup_error) => error.context(format!(
                "sandbox ZFS heartbeat handoff failed and cleanup remains retryable: {cleanup_error}"
            )),
        });
    }
    Ok(SandboxPreparedWorkspace::without_provider(
        PreparedWorkspace {
            exec_path: output.exec_path,
            working_copy: mode,
            provider: SnapshotProviderKind::Zfs,
            cleanup_token,
        },
    ))
}

/// The operator-facing sentence for `--fs-snapshots agentharborfs` when the
/// explicitly requested provider cannot be used.
///
/// Sharing one sentence across both failure shapes is deliberate. An explicit
/// request can miss in two ways that are indistinguishable from outside the
/// process: the provider can score itself unusable before it is tried, or it
/// can accept the request and then fail while initializing (for example when
/// the AgentHarborFS control plane — the `ah-fs-snapshots-daemon` supervisor on
/// Unix, the WinFSP control file on Windows — is not reachable). Either way the
/// operator asked for AgentHarborFS and did not get it, and the thing to check
/// is the same. Only the first shape used to say so; the second surfaced as a
/// bare `AgentHarborFS provider failed: <plumbing error>` whose leading line
/// named neither the requested provider nor anything actionable.
const AGENTHARBORFS_EXPLICIT_REQUEST_UNAVAILABLE: &str = "AgentHarborFS provider explicitly requested but not available or failed to initialize. \
     Check that an AgentHarborFS control endpoint is available for this platform \
     (for Windows WinFSP mounts, this is typically <drive>:\\.agentharborfs\\control).";

/// Wrap a provider-initialization failure in
/// [`AGENTHARBORFS_EXPLICIT_REQUEST_UNAVAILABLE`], keeping `cause` in the
/// `anyhow` chain so the plumbing detail is still reported underneath.
fn agentharborfs_explicit_request_unavailable<E>(cause: E) -> anyhow::Error
where
    E: std::error::Error + Send + Sync + 'static,
{
    anyhow::Error::new(cause).context(AGENTHARBORFS_EXPLICIT_REQUEST_UNAVAILABLE)
}

async fn prepare_workspace_with_fallback_owned(
    workspace_path: &std::path::Path,
    fs_snapshots: FsSnapshotsType,
    agentharborfs_socket: Option<&std::path::Path>,
    branch_id: Option<&str>,
    path_policy: Option<agentharborfs_core::PathPolicyConfig>,
    native_source: Option<&Path>,
) -> Result<SandboxPreparedWorkspace> {
    // Providers receive the whole workspace, independently of the launch cwd.
    let native_source = native_source.unwrap_or(workspace_path);
    let fs_provider = convert_fs_snapshots_type(fs_snapshots);
    // Handle explicit provider selection or auto-detection
    match fs_provider {
        FsProviderArg::Disable => {
            tracing::info!("Filesystem snapshots disabled by user request");
            return Ok(SandboxPreparedWorkspace::without_provider(
                PreparedWorkspace {
                    exec_path: workspace_path.to_path_buf(),
                    working_copy: WorkingCopyMode::InPlace,
                    provider: SnapshotProviderKind::Disable,
                    cleanup_token: ah_fs_snapshots::generate_unique_id(),
                },
            ));
        }
        FsProviderArg::AgentHarborFs => {
            // F16: Enhanced telemetry for AgentHarborFS provider selection
            tracing::info!(
                target: "ah::sandbox::agentharborfs",
                provider_requested = "agentharborfs",
                workspace_path = %workspace_path.display(),
                platform = std::env::consts::OS,
                "AgentHarborFS provider explicitly requested for sandbox"
            );

            let provider = {
                let p = ah_fs_snapshots::AgentHarborFsProvider::new();
                match path_policy.clone() {
                    Some(policy) => p.with_path_policy(policy),
                    None => p,
                }
            };

            // Hint the interpose daemon to place its runtime/socket inside the prepared
            // Create a workspace-local runtime directory for any auxiliary files, but do NOT
            // create a symlink for the socket or override AGENTHARBORFS_INTERPOSE_SOCKET.
            // macOS has a 104-character limit on Unix domain socket paths, and workspace-
            // local paths often exceed this limit. We preserve the actual daemon socket path.
            #[cfg(target_os = "macos")]
            {
                use std::fs;
                let hinted_runtime = workspace_path.join(".agentharborfs-runtime");
                if let Err(err) = fs::create_dir_all(&hinted_runtime) {
                    tracing::warn!(
                        error = %ErrorChain(&err),
                        path = %hinted_runtime.display(),
                        "Failed to create AgentHarborFS runtime directory"
                    );
                } else {
                    // Only set runtime dir, NOT socket path (preserve actual daemon socket)
                    std::env::set_var("AGENTHARBORFS_INTERPOSE_RUNTIME_DIR", &hinted_runtime);
                    if let Ok(socket) = std::env::var("AGENTHARBORFS_INTERPOSE_SOCKET") {
                        tracing::info!(
                            runtime_dir = %hinted_runtime.display(),
                            socket = %socket,
                            socket_len = socket.len(),
                            "Using actual socket path (no symlink, avoids 104-char limit)"
                        );
                    }
                }
            }

            if let Some(socket_path) = agentharborfs_socket {
                let effective_socket: PathBuf = socket_path.to_path_buf();

                #[cfg(not(target_os = "windows"))]
                {
                    // Export the supplied socket so downstream steps (hints, shim) see it.
                    std::env::set_var("AGENTHARBORFS_INTERPOSE_SOCKET", &effective_socket);
                    if let Some(parent) = effective_socket.parent() {
                        std::env::set_var("AGENTHARBORFS_INTERPOSE_RUNTIME_DIR", parent);
                    }
                }
                let effective_socket =
                    normalize_agentharborfs_control_endpoint(workspace_path, &effective_socket);

                #[cfg(target_os = "windows")]
                {
                    std::env::set_var("AGENTHARBORFS_CONTROL_PATH", &effective_socket);
                }

                // Use existing daemon socket
                tracing::info!(
                    target: "ah::sandbox::agentharborfs",
                    socket = %effective_socket.display(),
                    transport = if cfg!(target_os = "linux") {
                        "fuse"
                    } else if cfg!(target_os = "windows") {
                        "winfsp"
                    } else {
                        "interpose"
                    },
                    "Connecting to existing AgentHarborFS control endpoint"
                );
                let mode = WorkingCopyMode::CowOverlay; // Default for socket reuse
                match provider.prepare_writable_workspace_with_socket(
                    workspace_path,
                    mode,
                    &effective_socket,
                ) {
                    Ok(workspace) => {
                        // Propagate the actual socket/runtime into the parent env so the
                        // shim sees it even if the original env lacked these vars.
                        #[cfg(not(target_os = "windows"))]
                        {
                            if effective_socket != socket_path {
                                std::env::set_var(
                                    "AGENTHARBORFS_INTERPOSE_SOCKET",
                                    &effective_socket,
                                );
                            }
                            if let Some(parent) = effective_socket.parent() {
                                std::env::set_var("AGENTHARBORFS_INTERPOSE_RUNTIME_DIR", parent);
                            }
                        }
                        tracing::info!(
                            target: "ah::sandbox::agentharborfs",
                            provider = "AgentHarborFS",
                            mode = ?mode,
                            agentharborfs_socket = %socket_path.display(),
                            exec_path = %workspace.exec_path.display(),
                            cleanup_token = %workspace.cleanup_token,
                            transport = if cfg!(target_os = "linux") {
                                "fuse"
                            } else if cfg!(target_os = "windows") {
                                "winfsp"
                            } else {
                                "interpose"
                            },
                            "Successfully prepared AgentHarborFS workspace with existing control endpoint"
                        );
                        return Ok(SandboxPreparedWorkspace::with_provider(workspace, provider));
                    }
                    Err(e) => {
                        tracing::warn!(
                            target: "ah::sandbox::agentharborfs",
                            socket = %socket_path.display(),
                            error = %ErrorChain(&e),
                            "Failed to prepare AgentHarborFS workspace with existing daemon"
                        );
                    }
                }
            } else {
                // Auto-discover daemon or start new one
                tracing::debug!(
                    target: "ah::sandbox::agentharborfs",
                    "Detecting AgentHarborFS capabilities for workspace"
                );
                let capabilities = provider.detect_capabilities(workspace_path);

                tracing::info!(
                    target: "ah::sandbox::agentharborfs",
                    capability_score = capabilities.score,
                    supports_cow_overlay = capabilities.supports_cow_overlay,
                    notes = ?capabilities.notes,
                    "AgentHarborFS capability detection completed"
                );

                if capabilities.score > 0 {
                    let mode = WorkingCopyMode::Isolated;
                    tracing::debug!(
                        target: "ah::sandbox::agentharborfs",
                        mode = ?mode,
                        branch_id = ?branch_id,
                        "Trying AgentHarborFS workspace preparation mode"
                    );

                    // Use branch reuse if a branch_id was provided
                    let result = if let Some(existing_branch) = branch_id {
                        tracing::info!(
                            target: "ah::sandbox::agentharborfs",
                            branch_id = %existing_branch,
                            "Reusing existing AgentHarborFS branch for persistence"
                        );
                        provider.prepare_writable_workspace_with_branch(
                            workspace_path,
                            mode,
                            existing_branch,
                        )
                    } else {
                        provider.prepare_writable_workspace(workspace_path, mode)
                    };

                    match result {
                        Ok(workspace) => {
                            tracing::info!(
                                target: "ah::sandbox::agentharborfs",
                                provider = "AgentHarborFS",
                                mode = ?workspace.working_copy,
                                exec_path = %workspace.exec_path.display(),
                                cleanup_token = %workspace.cleanup_token,
                                transport = if cfg!(target_os = "linux") {
                                    "fuse"
                                } else if cfg!(target_os = "windows") {
                                    "winfsp"
                                } else {
                                    "interpose"
                                },
                                branch_reused = branch_id.is_some(),
                                "Successfully prepared AgentHarborFS sandbox workspace"
                            );
                            return Ok(SandboxPreparedWorkspace::with_provider(
                                workspace, provider,
                            ));
                        }
                        Err(err) => {
                            return Err(agentharborfs_explicit_request_unavailable(err));
                        }
                    }
                }
            }
            return Err(anyhow::anyhow!(AGENTHARBORFS_EXPLICIT_REQUEST_UNAVAILABLE));
        }
        FsProviderArg::AgentHarborFsFuse => {
            // The `agentharborfs-fuse` provider name is intentionally cross-platform — it
            // refers to "AgentHarborFS using the kernel-mount overlay backend", which is
            // libfuse on Linux, macFUSE on macOS, and **WinFSP on Windows**. Use a
            // platform-specific label in user-facing log messages so the operator
            // sees the actual transport, not the cross-platform shorthand.
            #[cfg(target_os = "windows")]
            let transport_label = "WinFSP";
            #[cfg(target_os = "macos")]
            let transport_label = "macFUSE";
            #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
            let transport_label = "FUSE";

            tracing::info!(
                target: "ah::sandbox::agentharborfs",
                provider_requested = "agentharborfs-fuse",
                workspace_path = %workspace_path.display(),
                platform = std::env::consts::OS,
                transport = transport_label,
                "AgentHarborFS {} mode explicitly requested for sandbox", transport_label
            );

            // Fail fast with an actionable diagnostic when the host can't mount
            // AgentHarborFS in its default `allow_other` configuration. The user
            // explicitly asked for the FUSE backend, so a clear error beats an
            // opaque mount failure deep inside the daemon. Mirrors the probe
            // surfaced by `ah health --fuse-preflight`.
            let preflight = agentharborfs_proto::fuse_preflight::probe();
            if !preflight.usable {
                return Err(anyhow::anyhow!(
                    "AgentHarborFS FUSE backend was requested (--fs-provider agentharborfs-fuse) but is not usable on this host: {}{}",
                    preflight.reason.as_deref().unwrap_or("FUSE unavailable"),
                    preflight
                        .remediation
                        .as_deref()
                        .map(|r| format!("\nRemediation: {r}"))
                        .unwrap_or_default(),
                ));
            }

            // The compiled §5.2 path-class policy must be attached for the
            // `agentharborfs-fuse` / `agentharborfs-winfsp` spelling too, not only for
            // the `agentharborfs` auto-select spelling.  Two reasons, both
            // load-bearing on Windows:
            //
            //   1. It is the policy the branch enforces per-session
            //      (blacklist / overlay-backed cache / carve-out —
            //      `specs/Sandboxing/Local-Sandboxing-on-Windows.md`
            //      §5.2, milestones M2–M4).  Without it those classes were
            //      simply not enforced for this spelling.
            //   2. `PathPolicyConfig::workspace_roots` is the ONLY
            //      per-branch record of the workspace's absolute host
            //      path, and the WinFsp host needs it to derive the
            //      redirected drive's root for read-only passthrough (see
            //      `drive_root_from_workspace_roots` in
            //      `crates/agentharborfs-winfsp-host/src/main.rs`).  A single
            //      host process serves branches for many workspaces, so
            //      its process-wide `overlay.lower_root` cannot stand in:
            //      when it does not match, passthrough fails closed and
            //      the sandboxed child cannot even load its own image off
            //      the redirected drive (`STATUS_DLL_NOT_FOUND`).
            let provider = {
                let p = ah_fs_snapshots::AgentHarborFsProvider::with_mode(
                    ah_fs_snapshots::AgentHarborFsMode::Fuse,
                );
                match path_policy.clone() {
                    Some(policy) => p.with_path_policy(policy),
                    None => p,
                }
            };
            let capabilities = provider.detect_capabilities(workspace_path);

            if capabilities.score > 0 {
                let mode = WorkingCopyMode::CowOverlay;
                let result = if let Some(existing_branch) = branch_id {
                    provider.prepare_writable_workspace_with_branch(
                        workspace_path,
                        mode,
                        existing_branch,
                    )
                } else {
                    provider.prepare_writable_workspace(workspace_path, mode)
                };

                match result {
                    Ok(workspace) => {
                        let provider_label = format!("AgentHarborFS-{}", transport_label);
                        tracing::info!(
                            target: "ah::sandbox::agentharborfs",
                            provider = %provider_label,
                            mode = ?mode,
                            exec_path = %workspace.exec_path.display(),
                            "Successfully prepared AgentHarborFS {} workspace", transport_label
                        );
                        return Ok(SandboxPreparedWorkspace::with_provider(workspace, provider));
                    }
                    Err(err) => {
                        tracing::error!(
                            target: "ah::sandbox::agentharborfs",
                            error = %ErrorChain(&err),
                            "AgentHarborFS {} mode failed", transport_label
                        );
                    }
                }
            }
            return Err(anyhow::anyhow!(
                "AgentHarborFS {} mode explicitly requested but failed. \
                     On macOS, ensure macFUSE is installed and a FUSE mount is active. \
                     On Linux, ensure libfuse is available. \
                     On Windows, ensure WinFSP is installed and the agentharborfs-winfsp-host binary is present.",
                transport_label
            ));
        }
        FsProviderArg::AgentHarborFsInterpose => {
            #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
            {
                tracing::info!(
                    target: "ah::sandbox::agentharborfs",
                    provider_requested = "agentharborfs-interpose",
                    workspace_path = %workspace_path.display(),
                    "AgentHarborFS interpose mode explicitly requested for sandbox"
                );

                // Same reasoning as the `AgentHarborFsFuse` arm above: the
                // per-branch §5.2 policy carries both the path classes the
                // branch enforces and the workspace's absolute host path,
                // which the WinFsp host needs to derive the redirected
                // drive's root for read-only passthrough.  Interpose
                // sessions install the same drive redirect (see
                // `use_winfsp_overlay_redirect`), so omitting the policy
                // here breaks the child's own image load exactly as it did
                // for the WinFsp spelling.
                let provider = {
                    let p = ah_fs_snapshots::AgentHarborFsProvider::with_mode(
                        ah_fs_snapshots::AgentHarborFsMode::Interpose,
                    );
                    match path_policy.clone() {
                        Some(policy) => p.with_path_policy(policy),
                        None => p,
                    }
                };
                let capabilities = provider.detect_capabilities(workspace_path);

                // Carries the provider's own error out of the attempt block so
                // the returned error can chain it instead of discarding it.
                let mut interpose_failure: Option<anyhow::Error> = None;

                if capabilities.score > 0 {
                    let mode = WorkingCopyMode::CowOverlay;
                    let result = if let Some(existing_branch) = branch_id {
                        provider.prepare_writable_workspace_with_branch(
                            workspace_path,
                            mode,
                            existing_branch,
                        )
                    } else {
                        provider.prepare_writable_workspace(workspace_path, mode)
                    };

                    match result {
                        Ok(workspace) => {
                            tracing::info!(
                                target: "ah::sandbox::agentharborfs",
                                provider = "AgentHarborFS-Interpose",
                                mode = ?mode,
                                exec_path = %workspace.exec_path.display(),
                                "Successfully prepared AgentHarborFS interpose workspace"
                            );
                            return Ok(SandboxPreparedWorkspace::with_provider(
                                workspace, provider,
                            ));
                        }
                        Err(err) => {
                            // This is the site the whole [`ErrorChain`] sweep
                            // came from: plain `%err` printed only the
                            // OUTERMOST context, so a bench cell reported
                            // `spawning <path>\agentharborfs-winfsp-host.exe`
                            // with no OS error at all and there was nothing to
                            // diagnose from. See [`ErrorChain`] for why every
                            // `error = %…` site in this module now wraps.
                            tracing::error!(
                                target: "ah::sandbox::agentharborfs",
                                error = %ErrorChain(&err),
                                "AgentHarborFS interpose mode failed"
                            );
                            interpose_failure = Some(err.into());
                        }
                    }
                }
                // Chain the provider's own error as the source rather than
                // replacing it with advice. `Ensure the daemon is running` is
                // a guess; the provider already knows what actually broke.
                let advice = "AgentHarborFS interpose mode explicitly requested but failed. \
                     Ensure the AgentHarborFS daemon is running: just start-ah-fs-snapshots-daemon";
                return Err(match interpose_failure {
                    Some(err) => err.context(advice),
                    None => anyhow::anyhow!(advice),
                });
            }
            #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
            {
                return Err(anyhow::anyhow!(
                    "AgentHarborFS interpose mode is not supported on this platform."
                ));
            }
        }
        FsProviderArg::AgentHarborFsFskit => {
            #[cfg(target_os = "macos")]
            {
                tracing::info!(
                    target: "ah::sandbox::agentharborfs",
                    provider_requested = "agentharborfs-fskit",
                    workspace_path = %workspace_path.display(),
                    "AgentHarborFS FSKit mode explicitly requested for sandbox"
                );

                let provider = ah_fs_snapshots::AgentHarborFsProvider::with_mode(
                    ah_fs_snapshots::AgentHarborFsMode::FSKit,
                );
                let capabilities = provider.detect_capabilities(workspace_path);

                if capabilities.score > 0 {
                    let mode = WorkingCopyMode::CowOverlay;
                    let result = if let Some(existing_branch) = branch_id {
                        provider.prepare_writable_workspace_with_branch(
                            workspace_path,
                            mode,
                            existing_branch,
                        )
                    } else {
                        provider.prepare_writable_workspace(workspace_path, mode)
                    };

                    match result {
                        Ok(workspace) => {
                            tracing::info!(
                                target: "ah::sandbox::agentharborfs",
                                provider = "AgentHarborFS-FSKit",
                                mode = ?mode,
                                exec_path = %workspace.exec_path.display(),
                                "Successfully prepared AgentHarborFS FSKit workspace"
                            );
                            return Ok(SandboxPreparedWorkspace::with_provider(
                                workspace, provider,
                            ));
                        }
                        Err(err) => {
                            tracing::error!(
                                target: "ah::sandbox::agentharborfs",
                                error = %ErrorChain(&err),
                                "AgentHarborFS FSKit mode failed"
                            );
                        }
                    }
                }
                return Err(anyhow::anyhow!(
                    "AgentHarborFS FSKit mode explicitly requested but failed. \
                     Ensure macOS 15.4+ and the AgentHarborFS FSKit extension is activated \
                     in System Settings → General → Login Items & Extensions → File System Extensions."
                ));
            }
            #[cfg(not(target_os = "macos"))]
            {
                return Err(anyhow::anyhow!(
                    "AgentHarborFS FSKit mode is only supported on macOS 15.4+. \
                     Use --fs-snapshots=agentharborfs-fuse on Linux."
                ));
            }
        }
        FsProviderArg::Zfs => {
            #[cfg(feature = "zfs")]
            {
                let workspace_path = native_source;
                tracing::info!("Trying ZFS provider (explicitly requested)");
                let provider = ah_fs_snapshots::ZfsProvider::new();
                let capabilities = provider.detect_capabilities(workspace_path);

                if capabilities.score > 0 {
                    let mode = WorkingCopyMode::Isolated;
                    tracing::debug!(
                        mode = ?mode,
                        branch_id = ?branch_id,
                        "Trying ZFS workspace preparation mode"
                    );

                    return prepare_durable_zfs_workspace(workspace_path, mode, branch_id)
                        .await
                        .context("ZFS provider explicitly requested but failed");
                }
                return Err(anyhow::anyhow!(
                    "ZFS provider explicitly requested but not available"
                ));
            }
            #[cfg(not(feature = "zfs"))]
            {
                return Err(anyhow::anyhow!(
                    "ZFS provider requested but not compiled (missing 'zfs' feature)"
                ));
            }
        }
        FsProviderArg::Btrfs => {
            #[cfg(feature = "btrfs")]
            {
                let workspace_path = native_source;
                tracing::info!("Trying Btrfs provider (explicitly requested)");
                let provider = ah_fs_snapshots::BtrfsProvider::new();
                let capabilities = provider.detect_capabilities(workspace_path);

                if capabilities.score > 0 {
                    let mode = WorkingCopyMode::Isolated;
                    tracing::debug!(
                        mode = ?mode,
                        branch_id = ?branch_id,
                        "Trying Btrfs workspace preparation mode"
                    );

                    // Use branch reuse if a branch_id was provided
                    let result = if let Some(existing_branch) = branch_id {
                        tracing::info!(
                            branch_id = %existing_branch,
                            "Reusing existing Btrfs subvolume for persistence"
                        );
                        provider.prepare_writable_workspace_with_branch(
                            workspace_path,
                            mode,
                            existing_branch,
                        )
                    } else {
                        provider.prepare_writable_workspace(workspace_path, mode)
                    };

                    match result {
                        Ok(workspace) => {
                            tracing::info!(
                                provider = "Btrfs",
                                mode = ?workspace.working_copy,
                                branch_reused = branch_id.is_some(),
                                "Successfully prepared Btrfs workspace"
                            );
                            return Ok(SandboxPreparedWorkspace::with_provider(
                                workspace, provider,
                            ));
                        }
                        Err(err) => {
                            return Err(anyhow::anyhow!(
                                "Btrfs provider explicitly requested but failed: {err}"
                            ));
                        }
                    }
                }
                let notes = capabilities.notes.join("; ");
                tracing::warn!(
                    provider = "Btrfs",
                    score = capabilities.score,
                    notes = %notes,
                    "Btrfs provider detection failed"
                );
                return Err(anyhow::anyhow!(
                    "Btrfs provider explicitly requested but not available: {notes}"
                ));
            }
            #[cfg(not(feature = "btrfs"))]
            {
                return Err(anyhow::anyhow!(
                    "Btrfs provider requested but not compiled (missing 'btrfs' feature)"
                ));
            }
        }
        FsProviderArg::Git => {
            tracing::info!("Trying Git provider (explicitly requested)");
            let provider = ah_fs_snapshots::GitProvider::new();
            let capabilities = provider.detect_capabilities(workspace_path);

            if capabilities.score > 0 {
                let mode = WorkingCopyMode::Isolated;
                let result = if let Some(existing_branch) = branch_id {
                    tracing::info!(
                        branch_id = %existing_branch,
                        "Reusing existing Git worktree for persistence"
                    );
                    provider.prepare_writable_workspace_with_branch(
                        workspace_path,
                        mode,
                        existing_branch,
                    )
                } else {
                    provider.prepare_writable_workspace(workspace_path, mode)
                };

                match result {
                    Ok(workspace) => {
                        tracing::info!(
                            provider = "Git",
                            mode = ?workspace.working_copy,
                            branch_reused = branch_id.is_some(),
                            "Successfully prepared Git workspace"
                        );
                        return Ok(SandboxPreparedWorkspace::with_provider(workspace, provider));
                    }
                    Err(err) => {
                        return Err(anyhow::anyhow!(
                            "Git provider explicitly requested but failed: {err}"
                        ));
                    }
                }
            }
            return Err(anyhow::anyhow!(
                "Git provider explicitly requested but not available"
            ));
        }
        FsProviderArg::Auto => {
            // `auto` is the shared selection (WA3b G1-1, A7): the provider
            // `resolve_workspace_prepare_fs_snapshots` picks from the same
            // probe every other launcher uses, prepared by that provider's
            // explicit arm above. No private cascade: a failure of the chosen
            // provider is reported with every probed provider's notes and is
            // not replaced by the next one
            // (`specs/CLI-FS-Snapshot-Provider-Selection.md` § Selection).
            let capabilities = ah_fs_snapshots::probe_all_providers(native_source)
                .map_err(|err| anyhow::anyhow!("probe the snapshot providers: {err}"))?;
            if let Some(chosen) = sandbox_auto_choice(&capabilities) {
                tracing::info!(
                    target: "ah::sandbox::provider",
                    workspace_path = %workspace_path.display(),
                    provider = ?chosen,
                    "Auto-selected the filesystem snapshot provider through the shared selection"
                );
                return Box::pin(prepare_workspace_with_fallback_owned(
                    workspace_path,
                    chosen,
                    agentharborfs_socket,
                    branch_id,
                    path_policy,
                    Some(native_source),
                ))
                .await
                .map_err(|err| auto_selection_failure(chosen, err, &capabilities));
            }
        }
    }

    tracing::warn!(
        "No filesystem snapshot providers available; falling back to in-place workspace"
    );
    Ok(SandboxPreparedWorkspace::without_provider(
        PreparedWorkspace {
            exec_path: workspace_path.to_path_buf(),
            working_copy: WorkingCopyMode::InPlace,
            provider: SnapshotProviderKind::Disable,
            cleanup_token: ah_fs_snapshots::generate_unique_id(),
        },
    ))
}

/// The directory holding the daemon endpoint of the interpose branch this
/// process is confirmed bound to (`ah branch exec`), for a sandbox started
/// here to keep reachable: its command stays bound
/// (`specs/CLI/snapshot.md` § `ah branch exec`, "Branches isolated by process
/// interposition"). `None` outside an interpose branch.
#[cfg(target_os = "linux")]
fn inherited_interpose_runtime_dir() -> Option<String> {
    use crate::branch_context::{BranchView, ViewPresence};
    let BranchView::Interposed(view) = crate::branch_context::inherited_branch_view()? else {
        return None;
    };
    if crate::branch_context::interpose_presence(&view) != ViewPresence::Inside {
        return None;
    }
    view.endpoint.parent().map(|dir| dir.to_string_lossy().into_owned())
}

/// The provider `ah sandbox --fs-snapshots auto` prepares with, from the
/// probe of every compiled-in provider: the winner of the shared selection
/// (`ah_fs_snapshots::select_best_provider_index`) mapped through
/// [`crate::agent::workspace::resolve_workspace_prepare_fs_snapshots`], as
/// `ah agent workspace prepare` and `ah branch create` resolve it. `None`
/// when no provider is usable here: the sandbox then runs in place.
fn sandbox_auto_choice(
    capabilities: &[ah_fs_snapshots::ProviderCapabilities],
) -> Option<FsSnapshotsType> {
    let best = &capabilities[ah_fs_snapshots::select_best_provider_index(capabilities)?];
    let best_cow = match best.kind {
        SnapshotProviderKind::Zfs => Some(FsSnapshotsType::Zfs),
        SnapshotProviderKind::Btrfs => Some(FsSnapshotsType::Btrfs),
        SnapshotProviderKind::AgentHarborFs => Some(FsSnapshotsType::AgentHarborFs),
        _ => None,
    };
    let (chosen, diagnostic) = crate::agent::workspace::resolve_workspace_prepare_fs_snapshots(
        FsSnapshotsType::Auto,
        WorkingCopyMode::Isolated,
        best_cow,
    );
    if let Some(diagnostic) = diagnostic {
        tracing::warn!(target: "ah::sandbox::provider", "{diagnostic}");
    }
    Some(chosen)
}

/// The error of an `auto` preparation whose chosen provider failed: that
/// failure, and every probed provider's score and notes (A7: "`auto` reports
/// the top-ranked provider's failure").
fn auto_selection_failure(
    chosen: FsSnapshotsType,
    err: anyhow::Error,
    capabilities: &[ah_fs_snapshots::ProviderCapabilities],
) -> anyhow::Error {
    let probed: Vec<String> = capabilities
        .iter()
        .map(|caps| {
            format!(
                "{:?} (score {}): {}",
                caps.kind,
                caps.score,
                caps.notes.join("; ")
            )
        })
        .collect();
    err.context(format!(
        "--fs-snapshots auto selected {} through the shared selection, and it failed; \
         probed providers: {}",
        chosen.as_config_str(),
        probed.join(" | ")
    ))
}

#[cfg(test)]
mod wa3b_auto_tests {
    use super::*;

    fn caps(
        kind: SnapshotProviderKind,
        score: u8,
        note: &str,
    ) -> ah_fs_snapshots::ProviderCapabilities {
        ah_fs_snapshots::ProviderCapabilities {
            kind,
            score,
            supports_cow_overlay: score > 10,
            notes: vec![note.to_string()],
            metadata: std::collections::HashMap::new(),
        }
    }

    /// WA3b G1-1: for the same capability list, `ah sandbox`'s `auto`
    /// prepares with the provider the shared resolution returns, and a
    /// failure of that provider is reported with every probed provider's
    /// notes rather than replaced by the next one. Red before: the `auto`
    /// arm tried AgentHarborFS, then ZFS, Btrfs and Git in its own order,
    /// and swallowed each failure.
    #[test]
    fn wa3b_sandbox_auto_composes_the_shared_selection() {
        let probed = vec![
            caps(SnapshotProviderKind::Zfs, 90, "zfs dataset tank/ws"),
            caps(SnapshotProviderKind::Btrfs, 0, "not a btrfs subvolume"),
            caps(
                SnapshotProviderKind::AgentHarborFs,
                80,
                "agentharborfs fuse mount",
            ),
            caps(SnapshotProviderKind::Git, 10, "git repository"),
        ];
        let best_cow =
            match &probed[ah_fs_snapshots::select_best_provider_index(&probed).unwrap()].kind {
                SnapshotProviderKind::Zfs => Some(FsSnapshotsType::Zfs),
                other => panic!("unexpected winner {other:?}"),
            };
        let shared = crate::agent::workspace::resolve_workspace_prepare_fs_snapshots(
            FsSnapshotsType::Auto,
            WorkingCopyMode::Isolated,
            best_cow,
        )
        .0;
        assert_eq!(sandbox_auto_choice(&probed), Some(shared));
        assert_eq!(shared, FsSnapshotsType::Zfs);

        // Only Git usable: the shared resolution's Git, not in place.
        let git_only = vec![
            caps(SnapshotProviderKind::AgentHarborFs, 0, "no mount"),
            caps(SnapshotProviderKind::Git, 10, "git repository"),
        ];
        assert_eq!(sandbox_auto_choice(&git_only), Some(FsSnapshotsType::Git));
        // Nothing usable: in place.
        let none = vec![caps(SnapshotProviderKind::Git, 0, "not a repository")];
        assert_eq!(sandbox_auto_choice(&none), None);

        let report = format!(
            "{:#}",
            auto_selection_failure(
                FsSnapshotsType::Zfs,
                anyhow::anyhow!("zfs clone refused"),
                &probed
            )
        );
        assert!(report.contains("zfs clone refused"), "{report}");
        for caps in &probed {
            assert!(
                report.contains(&caps.notes[0]),
                "{report} names {:?}",
                caps.kind
            );
        }
    }
}

/// Plan the path-preserving bind of a snapshot or branch inside this sandbox
/// ([`crate::branch_context::plan_view_binding`]), with the sandbox's own
/// writable paths taken into account.
///
/// `--mount-rw`/`rw-paths` persist to the host
/// (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` §5.4.1). `sandbox-core`
/// bind-mounts each of them onto itself before it binds the snapshot, so a
/// snapshot bound over a whole dataset covered every one beside the
/// repository, and their writes went into the snapshot and were lost with it.
/// They are handed to the planner, which carries them across the bind (or
/// keeps the bind narrow when one contains the repository). Each is made
/// absolute and canonical the way the self-bind will resolve it: a carried
/// path must be the real directory, not a symlink to it.
#[cfg(target_os = "linux")]
pub(crate) fn plan_sandbox_view_binding(
    exec_path: &Path,
    source_path: &Path,
    mounts: &[crate::branch_context::MountEntry],
    live_paths: &[PathBuf],
    config: &SandboxConfig,
) -> Result<crate::branch_context::ViewBinding> {
    let rw_paths: Vec<PathBuf> = config
        .rw_paths
        .iter()
        .filter_map(|path| std::path::absolute(path).ok())
        .map(|path| path.canonicalize().unwrap_or(path))
        .collect();
    crate::branch_context::plan_view_binding(exec_path, source_path, mounts, live_paths, &rw_paths)
}

/// Writable workspace for an in-place launch or a launch already inside a
/// branch. A verified branch root takes precedence over workspace markers.
/// Git metadata outside that root is never added as another writable bind.
#[cfg(target_os = "linux")]
pub fn live_git_binds(working_dir: &Path, provider: Option<&SnapshotProviderKind>) -> Vec<PathBuf> {
    let canonical_cwd = working_dir.canonicalize().unwrap_or_else(|_| working_dir.to_path_buf());
    let working_dir = canonical_cwd.as_path();
    if let Some(view) = crate::branch_context::inherited_branch_view() {
        if working_dir.starts_with(view.visible_path())
            && crate::branch_context::claim_presence(&view)
                == crate::branch_context::ViewPresence::Inside
        {
            return vec![view.visible_path().to_path_buf()];
        }
    }
    // A managed Git snapshot is its worktree, even when its cache happens
    // to live below a source workspace marker. Its primary/shadow metadata
    // remains outside that view and must not become writable.
    if provider == Some(&SnapshotProviderKind::Git)
        || ah_fs_snapshots::GitProvider::new().owns_path(working_dir)
    {
        return ah_core::repository_isolation::usable_worktree(working_dir)
            .ok()
            .flatten()
            .map(|root| vec![root])
            .unwrap_or_else(|| vec![working_dir.to_path_buf()]);
    }
    ah_core::repository_isolation::workspace_root(working_dir)
        .map(|root| vec![root])
        .unwrap_or_else(|error| {
            tracing::warn!(working_dir = %working_dir.display(), "cannot resolve workspace: {error:#}");
            vec![working_dir.to_path_buf()]
        })
}

/// Create a sandbox instance configured from CLI parameters
#[cfg(target_os = "linux")]
#[derive(Debug, Clone)]
pub struct SandboxArgs<'a> {
    pub allow_network: bool,
    pub allow_containers: bool,
    pub allow_kvm: bool,
    pub seccomp: bool,
    pub seccomp_debug: bool,
    pub mount_rw: &'a [PathBuf],
    pub overlay: &'a [PathBuf],
    /// The process cwd, bound writable; `mount_rw` also binds the workspace.
    /// The private `/tmp`'s size is not set here: sandbox-core reads it from
    /// the process's `ProcessConfig::tmpfs_size` ([`resolved_tmpfs_size`]).
    pub working_dir: Option<&'a Path>,
    /// Writable cgroup-v2 root delegated exclusively to this invocation and
    /// the exact effective resource limits to enforce below it.
    pub cgroup: CgroupConfig,
    /// Static (default-deny) filesystem mode: seal the whole tree read-only
    /// and re-open only the workspace, `mount_rw`, the private `/tmp` and
    /// `/dev/shm`, and ephemeral overlays. See
    /// `specs/Sandboxing/Local-Sandboxing-on-Linux.md` §5.4.1.
    pub static_mode: bool,
    /// Paths hidden inside the sandbox in static mode (`--blacklist`).
    pub blacklist: &'a [PathBuf],
    /// Directories of the Agent Harbor endpoints the workload connects to
    /// (see [`ah_endpoint_dirs_from_env`]): carried into the sandbox and
    /// sealed read-only in every posture.
    pub ipc_endpoint_dirs: &'a [PathBuf],
    /// SDS7: the directory data sources the session is not granted, and the
    /// logins the launcher found on this host, hidden in every posture
    /// (`sandbox_fs::FilesystemConfig::hidden_paths`).
    pub data_source_hidden: &'a [PathBuf],
    /// What the spec's host view leaves out, hidden in every posture and
    /// covered after `data_source_hidden`. A path that belongs to both lists
    /// must be in that one: a default tool cache is never shown in it.
    pub host_view_hidden: &'a [PathBuf],
    /// SDS7: the granted directory data sources exposed read-only, bound
    /// read-only onto themselves so a writable area around them cannot
    /// re-open them (`sandbox_fs::FilesystemConfig::readonly_bind_mounts`).
    pub data_source_read_only: &'a [PathBuf],
    /// The directory of the Agent Harbor daemon this launch belongs to, for a
    /// launcher whose environment no longer names it: that daemon's state is
    /// hidden and its step-up factor file protected
    /// (`sandbox_core::Sandbox::with_agent_harbor_daemon_dir`). `None`
    /// resolves it from this process's environment.
    pub agent_harbor_daemon_dir: Option<&'a Path>,
    /// Let the workload start its own `ah sandbox`: delegate a cgroup subtree
    /// below the sandbox's limits (`--allow-nested-sandbox`,
    /// `specs/Sandboxing/Local-Sandboxing-on-Linux.md` §31).
    pub allow_nested_sandbox: bool,
}

/// Environment variables naming an Agent Harbor socket a sandboxed workload
/// connects to — the task manager's, the command-trace server's and the
/// recorder's session socket.
#[cfg(target_os = "linux")]
pub(crate) const AH_ENDPOINT_ENV_VARS: &[&str] = &[
    "AH_TASK_MANAGER_SOCKET",
    "AH_CMDTRACE_SOCKET",
    "AH_CMDTRACE_SESSION_SOCKET",
    "AH_CMDTRACE_PARENT_SOCKET",
    // The session's own scoped endpoints next to the task-manager socket:
    // only the endpoint directories named here stay visible in its directory.
    "AH_RECORDER_IPC_SOCKET",
    "AH_NOTIFICATION_SOCKET",
    // The recorder's notification sink
    // (`ah_core::expected_events_client::NOTIFICATION_SINK_ENV`): the
    // recorder listens there, outside the sandbox, and the request capture
    // inside connects to it, because it cannot bind the notification socket
    // in a read-only endpoint directory (specs/LLM-Request-Capture.md § "The
    // notification sink").
    "AH_NOTIFICATION_SINK_SOCKET",
    // The headless safety-prompt gate (milestone S4 of
    // specs/Agent-Safety-Prompts.md § "The headless surface cannot be a server
    // inside the sandbox"). The party that answers a headless safety prompt
    // runs OUTSIDE the sandbox, because the evidence it reads lives at a path
    // the sandboxed agent must never learn; what runs inside is a relay that
    // copies bytes, and this is the endpoint it copies them to. The variable
    // itself crosses because `crate::agent::start::SANDBOX_SAFETY_PATH_ENV_VARS`
    // names it; this list is
    // what makes its DIRECTORY visible, read-only, so `connect(2)` can reach
    // the socket inode while nothing inside can bind one in its place.
    "AH_SAFETY_PROMPT_SOCKET",
];

/// The directories of the endpoints [`AH_ENDPOINT_ENV_VARS`] name in this
/// process's environment.
///
/// `specs/Sandboxing/Local-Sandboxing-on-Linux.md` §5.4.1: every posture
/// hides the host session runtime directory, where these sockets normally
/// live, and an endpoint's directory is carried across read-only, so the
/// workload can connect to the socket but never bind one in its place.
#[cfg(target_os = "linux")]
pub(crate) fn ah_endpoint_dirs_from_env() -> Vec<PathBuf> {
    AH_ENDPOINT_ENV_VARS
        .iter()
        .filter_map(std::env::var_os)
        .filter_map(|socket| PathBuf::from(socket).parent().map(Path::to_path_buf))
        .filter(|dir| dir.is_absolute())
        .collect()
}

/// Bind the notification drain endpoints for the sandboxed workload's
/// session, when there is one (`crate::notification_drain::sandbox_drain_scope`):
/// the hook's (`native-hook`, M4), the Active Proxy note's (`proxy-inject`,
/// M5) and the session's own monitor's (`monitor`, M5), each scoped to the
/// session and its own reader. A nested `ah agent start` uses whichever its
/// session needs — the hook's for an agent with a verified hook, the note's for
/// a transparent-capture proxy running in here with an agent of the
/// `proxy-inject` tier, the monitor's for the agent's own `ah agent notifications`,
/// which records its presence and deliveries through it so the note never
/// delivers what it streams — and the others stay idle; none can drain another
/// session's queue or act as another reader.
///
/// Never fails the sandbox: no session means no endpoint (logged at `debug`),
/// and a bind failure is logged at `warn` — the reader inside then keeps the
/// database route, which the static posture denies.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn bind_sandbox_drain_endpoints(
    session_flag: Option<&str>,
    org_flag: Option<&str>,
    database_flag: Option<&Path>,
) -> Vec<crate::notification_drain::NotificationDrainEndpoint> {
    use crate::notification_drain::{DrainReader, NotificationDrainEndpoint};
    let Some(scope) = crate::notification_drain::sandbox_drain_scope(
        |name| std::env::var(name).ok(),
        session_flag,
        org_flag,
        database_flag,
        crate::agent::monitor::authenticated_org,
        || {
            crate::agent::monitor::session_database_path()
                .ok()
                .and_then(|path| std::path::absolute(path).ok())
        },
    ) else {
        tracing::debug!(
            component = "ah-cli",
            operation = "notification_drain",
            "no session was declared for the sandboxed workload (--session-id), or a sandbox job \
             carries no authenticated scope, so no notification drain endpoint is bound"
        );
        return Vec::new();
    };
    let mut endpoints = Vec::new();
    for reader in [
        DrainReader::Hook,
        DrainReader::ProxyInject,
        DrainReader::Monitor,
        DrainReader::TuiInject,
    ] {
        let scope = scope.with_reader(reader);
        let session_id = scope.session_id.clone();
        match NotificationDrainEndpoint::bind(scope) {
            Ok(endpoint) => {
                tracing::info!(
                    component = "ah-cli",
                    operation = "notification_drain",
                    session_id = %session_id,
                    reader = reader.name(),
                    socket_dir = %endpoint.socket_dir().display(),
                    "hosting the session's notification drain endpoint outside the sandbox; its \
                     directory is carried in read-only"
                );
                endpoints.push(endpoint);
            }
            Err(error) => {
                tracing::warn!(
                    component = "ah-cli",
                    operation = "notification_drain",
                    session_id = %session_id,
                    reader = reader.name(),
                    "could not bind the notification drain endpoint; its reader inside keeps the \
                     database route, which a static sandbox denies: {error:#}"
                );
            }
        }
    }
    endpoints
}

/// Create the connector proposal directory and its approver credential, as
/// their owner, for the daemon whose state lives in `daemon_dir` (`None`: the
/// daemon this process's environment names), and return the directory.
///
/// Runs before every sandbox is built, whether or not the launch has a
/// connector (`specs/Department-SaaS-Connectors.md` § "Approval Proposals",
/// "The approver credential"). The Linux sandbox hides only the Agent Harbor
/// state that exists when it starts, so a directory first created after a
/// sandbox started (by the daemon's first start, or by a later connector
/// launch) would be a path that sandbox's workload could have created
/// itself, approver credential included, and
/// `ah_extensions::proposal::ApproverCredentialDir::initialize` cannot tell a
/// credential it wrote from one of the same user's processes wrote. Created
/// here, both are hidden from every workload. Fail closed: a sandbox must not
/// start when they cannot be created.
#[cfg(target_os = "linux")]
pub(crate) fn initialize_connector_proposal_dir(daemon_dir: Option<&Path>) -> Result<PathBuf> {
    let directory = match daemon_dir {
        Some(dir) => dir.join(ah_domain_types::agent_harbor_state::CONNECTOR_PROPOSALS_DIR_NAME),
        None => ah_rest_server::handlers::proposals::default_proposal_dir().ok_or_else(|| {
            anyhow::anyhow!(
                "refusing to start a sandbox: the connector proposal directory cannot be resolved"
            )
        })?,
    };
    ah_rest_server::handlers::proposals::initialize_approver_credential(&directory).with_context(
        || {
            format!(
                "refusing to start a sandbox: the connector proposal directory {} could not be \
                 initialized",
                directory.display()
            )
        },
    )?;
    Ok(directory)
}

/// How the environment `ah sandbox` hands its workload changes for the
/// notification drain endpoints it hosts ([`bind_sandbox_drain_endpoints`]).
#[cfg(any(target_os = "linux", target_os = "macos", test))]
#[derive(Debug, Default, PartialEq, Eq)]
struct DrainHandoffEnv {
    /// Variables the workload must not inherit.
    remove: Vec<&'static str>,
    /// Variables the workload is given, each named once.
    set: Vec<(&'static str, String)>,
}

#[cfg(any(target_os = "linux", target_os = "macos", test))]
impl DrainHandoffEnv {
    /// Apply to an explicit environment list (what the Linux sandbox and the
    /// macOS daemon launch hand the workload).
    fn apply_to(&self, env_vars: &mut Vec<(String, String)>) {
        env_vars.retain(|(key, _)| {
            !self.remove.contains(&key.as_str()) && !self.set.iter().any(|(set, _)| set == key)
        });
        env_vars.extend(self.set.iter().map(|(key, value)| (key.to_string(), value.clone())));
    }

    /// Apply to this process's own environment, which the macOS local
    /// launcher's command inherits.
    #[cfg(target_os = "macos")]
    fn apply_to_process(&self) {
        for key in &self.remove {
            std::env::remove_var(key);
        }
        for (key, value) in &self.set {
            std::env::set_var(key, value);
        }
    }
}

/// The environment hand-off for `endpoints` and the declared `session`
/// (`specs/Agent-Notification-Channel.md` § "Who hosts it"): a drain
/// hand-off this process did not make belongs to someone else, and the
/// declaration (`AH_SANDBOX_SESSION_ID`) has been consumed, so neither
/// reaches the workload; the workload learns its declared session as
/// `AH_SESSION_ID`, the variable a nested `ah agent start` reads as its own,
/// and each endpoint's socket under its reader's variable with the session it
/// is scoped to (set once: every endpoint names the same session).
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn sandbox_drain_handoff_env(
    session: Option<&str>,
    endpoints: &[crate::notification_drain::NotificationDrainEndpoint],
) -> DrainHandoffEnv {
    drain_handoff_env(
        session,
        endpoints.iter().flat_map(|endpoint| endpoint.handoff_environment()),
    )
}

/// [`sandbox_drain_handoff_env`] over the endpoints' hand-off pairs.
#[cfg(any(target_os = "linux", target_os = "macos", test))]
fn drain_handoff_env(
    session: Option<&str>,
    handoffs: impl IntoIterator<Item = (&'static str, String)>,
) -> DrainHandoffEnv {
    use crate::notification_drain as drain;
    let mut handoff = DrainHandoffEnv {
        remove: vec![
            drain::ENV_NOTIFICATION_DRAIN_SOCKET,
            drain::ENV_NOTIFICATION_PROXY_DRAIN_SOCKET,
            drain::ENV_NOTIFICATION_MONITOR_SOCKET,
            drain::ENV_NOTIFICATION_TUI_DRAIN_SOCKET,
            drain::ENV_NOTIFICATION_DRAIN_SESSION_ID,
            drain::ENV_SANDBOX_SESSION_ID,
        ],
        set: Vec::new(),
    };
    if let Some(session) = session.map(str::trim).filter(|session| !session.is_empty()) {
        handoff.set.push(("AH_SESSION_ID", session.to_string()));
    }
    for (key, value) in handoffs {
        if !handoff.set.iter().any(|(existing, _)| *existing == key) {
            handoff.set.push((key, value));
        }
    }
    handoff
}

// New API with single config struct to reduce argument count
#[cfg(target_os = "linux")]
#[allow(unexpected_cfgs)] // seccomp feature may not be defined in all configurations
pub fn create_sandbox(args: SandboxArgs) -> Result<sandbox_core::Sandbox> {
    create_sandbox_beside_state_root(args, None)
}

/// Say on standard error that the named `overlay` is left out because a link
/// leads it into `hidden`: the "CLI user interface output" escape hatch of
/// `specs/Logging-Guidelines.md`.
#[cfg(target_os = "linux")]
fn say_an_overlay_is_left_out(overlay: &Path, hidden: &Path) {
    let notice = format!(
        "warning: the overlay {} is left out: it leads into {}, which this sandbox hides. \
         `--mount-rw` shows it, writable.\n",
        overlay.display(),
        hidden.display()
    );
    // A closed standard error does not end the launch.
    let _ = std::io::Write::write_all(&mut std::io::stderr(), notice.as_bytes());
}

/// [`create_sandbox`] for a launcher whose environment no longer names
/// `agent_harbor_state_root`, the managed state root of its launch.
#[cfg(target_os = "linux")]
#[allow(unexpected_cfgs)] // seccomp feature may not be defined in all configurations
fn create_sandbox_beside_state_root(
    args: SandboxArgs,
    agent_harbor_state_root: Option<&Path>,
) -> Result<sandbox_core::Sandbox> {
    use sandbox_core::NamespaceConfig;

    // Create namespace config with network namespace enabled by default for isolation
    // Network namespace provides: loopback only by default, no access to host network
    // When allow_network is true, slirp4netns will provide internet access
    //
    // Force single-UID **identity** mapping (ns-UID = host-UID = caller's real
    // UID) instead of the default devcontainer-like subordinate mapping
    // (ns-UID 0 → host-subuid, ns-UID 1000 → host-UID 1000).
    //
    // The subordinate variant is appropriate for *building* containers where
    // the workload doesn't need to read the caller's `$HOME`.  For
    // ``ah sandbox``'s typical workload — running tests / agents in a
    // workspace under ``$HOME`` — it breaks: the grandchild runs as the
    // subordinate UID during mount setup and chdir, and the kernel refuses
    // path traversal of ``~/`` (mode 0700, owner = caller's UID).  CAP_DAC_OVERRIDE
    // does not bypass DAC on files in a *parent* user namespace, so the cap held
    // by the ns-root doesn't help.
    //
    // Single-UID identity mapping sidesteps the whole class of failures: the
    // grandchild *is* the caller throughout, mount + chdir + every subsequent
    // operation hits the same DAC bits the caller already passes outside the
    // sandbox.  User-namespace isolation (separate net/pid/mount/ipc/uts/user
    // namespaces, dropped capabilities on exec) is preserved — user-ns owner
    // semantics grant CAP_SYS_ADMIN *inside the namespace* regardless of the
    // mapped UID, so mounts and other privileged setup still work.
    //
    // We map `real_uid → real_uid` (and the same for gid) so `getuid()` inside
    // the sandbox returns the caller's real UID rather than 0. Programs that
    // refuse to run as root (Claude Code's `--dangerously-skip-permissions`
    // guard, npm's root warnings, etc.) then accept the sandboxed process
    // without per-program escape hatches.
    // Every sandbox this function builds, `ah agent start`'s (also the one a
    // daemon task launches) and `ah sandbox run`'s (sandbox jobs and
    // execution sessions), with or without connectors: the connector proposal directory
    // and its approver credential exist before the workload can start.
    initialize_connector_proposal_dir(args.agent_harbor_daemon_dir)?;

    let real_uid = nix::unistd::Uid::current().as_raw();
    let real_gid = nix::unistd::Gid::current().as_raw();
    let namespace_config = NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: true,
        ipc_ns: true,
        net_ns: true, // Network isolation enabled by default
        time_ns: false,
        uid_map: Some(format!("{} {} 1", real_uid, real_uid)),
        gid_map: Some(format!("{} {} 1", real_gid, real_gid)),
    };

    let mut sandbox = sandbox_core::Sandbox::with_namespace_config(namespace_config);

    #[allow(unexpected_cfgs)]
    #[cfg(not(feature = "seccomp"))]
    let _ = (args.seccomp, args.seccomp_debug);

    sandbox = sandbox.with_cgroups(args.cgroup);
    if args.allow_nested_sandbox {
        sandbox = sandbox.allowing_nested_sandboxes();
    }

    // If allow_network is true, configure network manager for internet access via slirp4netns
    // If false (default), network is isolated (loopback only)
    if args.allow_network {
        // Configure network manager with internet access enabled
        let net_config = sandbox_core::NetworkConfig {
            allow_internet: true,
            target_pid: None, // Will be set by the process manager
            slirp4netns_path: None,
            disable_ipv6: false,
            mtu: Some(1500),
            cidr: None,
        };
        sandbox = sandbox.with_network(net_config);
    }

    #[allow(unexpected_cfgs)]
    #[cfg(feature = "seccomp")]
    if args.seccomp {
        let root_dir = working_dir
            .map(|dir| dir.to_path_buf())
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")));

        let seccomp_config = sandbox_seccomp::SeccompConfig {
            debug_mode: args.seccomp_debug,
            supervisor_tx: None,
            root_dir,
        };
        sandbox = sandbox.with_seccomp(seccomp_config);
    }

    // `containers = false` denies the user namespace a rootless container
    // runtime starts with (Local-Sandboxing-on-Linux §9), on every launch
    // path built here. The mechanism is sandbox-core's namespace-creation
    // seccomp filter: the session sandbox's deny-risky filter's namespace
    // and terminal rules, installed on the workload right before its `execve`, so
    // the sandbox's own setup still creates its namespaces. The whole
    // deny-risky filter would also deny `ptrace` (which `debug = true`
    // grants), `mount`, `io_uring`, `keyctl` and socket families that
    // `containers` does not govern. A `user.max_user_namespaces` of 0 in the
    // sandbox's user namespace was the alternative; it leaves `unshare` of
    // the other namespace types to the missing capabilities instead of
    // denying it, and fails with `ENOSPC` rather than `EPERM`. With
    // `containers = true` only the terminal rules are installed, as on every
    // launch (§10), and a rootless runtime creates its user namespace as on
    // the host (§23).
    sandbox = sandbox.with_namespace_creation_denied(!args.allow_containers);

    if args.allow_containers || args.allow_kvm {
        if args.allow_containers && args.allow_kvm {
            sandbox = sandbox.with_container_and_vm_devices();
        } else if args.allow_containers {
            sandbox = sandbox.with_container_devices();
        } else if args.allow_kvm {
            sandbox = sandbox.with_vm_devices();
        }
    }

    let mut fs_config = sandbox_core::FilesystemConfig {
        static_mode: args.static_mode,
        // The library default blacklist (`/home`, `/etc/passwd`, ...) is a
        // placeholder that would hide the workspace and the identity files;
        // the CLI hides exactly what the user configured.
        blacklist_paths: args.blacklist.iter().map(|p| p.to_string_lossy().to_string()).collect(),
        ..sandbox_core::FilesystemConfig::default()
    };

    if let Some(dir) = args.working_dir {
        let dir_str = dir.to_string_lossy().to_string();
        fs_config.working_dir = Some(dir_str.clone());
        // Bind-mount the working directory so it's accessible in the sandbox's mount namespace.
        // This is critical for ZFS/Btrfs/Git providers that create mounts outside the sandbox.
        fs_config.bind_mounts.push((dir_str.clone(), dir_str));
    }

    for path in args.mount_rw {
        let path_str = path.to_string_lossy().to_string();
        fs_config.bind_mounts.push((path_str.clone(), path_str.clone()));
    }

    for path in args.overlay {
        // The sandbox itself would leave it out too, with a line in the log.
        let hidden = [args.blacklist, args.data_source_hidden]
            .into_iter()
            .find_map(|hidden| sandbox_core::process::led_into(path, hidden));
        if let Some(hidden) = hidden.filter(|_| args.static_mode) {
            say_an_overlay_is_left_out(path, hidden);
            continue;
        }
        fs_config.overlay_paths.push(path.to_string_lossy().to_string());
    }

    fs_config.ipc_endpoint_dirs =
        args.ipc_endpoint_dirs.iter().map(|p| p.to_string_lossy().to_string()).collect();
    // In this order. A cover carries the overlays below it with what is
    // mounted on them, so the places of logins are covered before the host
    // view, or an overlay carried through the host view's cover would show the
    // logins in it.
    fs_config.hidden_paths = args
        .data_source_hidden
        .iter()
        .chain(args.host_view_hidden)
        .map(|p| p.to_string_lossy().to_string())
        .collect();
    let host_view_alone = args
        .host_view_hidden
        .iter()
        .filter(|path| !args.data_source_hidden.contains(path))
        .cloned()
        .collect();
    for path in args.data_source_read_only {
        let path = path.to_string_lossy().to_string();
        fs_config.readonly_bind_mounts.push((path.clone(), path));
    }
    // Every posture hides the host's `/run`, where the fs-snapshots daemon
    // listens. An agent's snapshot hooks run `ah agent fs snapshot` inside
    // its dynamic-posture sandbox, so that posture carries the daemon's
    // directory across, read-only; static mode does not (spec §5.4.1).
    if !args.static_mode {
        if let Some(dir) = ah_domain_types::DaemonPaths::default()
            .socket_path()
            .parent()
            .filter(|dir| dir.is_absolute())
        {
            fs_config.ipc_endpoint_dirs.push(dir.to_string_lossy().to_string());
        }
    }

    // Dynamic mode (spec §5.4.3): the tree is sealed, and every write in the
    // homes outside the writable areas lands in a throwaway home layer. The
    // shared build caches are writable areas, so Rust builds stay warm.
    use sandbox_core::process::git_take_back::WorktreeTakeBack;
    let mut layer_config = home_layer_config();
    if !args.static_mode {
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from).filter(|h| h.is_absolute())
        {
            let account_home = ah_domain_types::agent_harbor_state::account_home_for_launch()?;
            let daemon_dir: Vec<PathBuf> =
                args.agent_harbor_daemon_dir.map(Path::to_path_buf).into_iter().collect();
            for dir in shared_build_cache_binds(
                &home,
                account_home.as_deref(),
                args.working_dir,
                &daemon_dir,
                |k| std::env::var(k).ok(),
            ) {
                // A cover carries these binds too, so one in a hidden place, or
                // outside the host view, is not shared: nobody named it.
                if crate::credentials::sandbox_hiding::tool_cache_is_hidden(
                    &dir,
                    &[
                        args.data_source_hidden,
                        args.host_view_hidden,
                        args.blacklist,
                    ],
                    args.agent_harbor_daemon_dir,
                    agent_harbor_state_root,
                ) {
                    continue;
                }
                let dir_str = dir.to_string_lossy().to_string();
                if !fs_config.bind_mounts.iter().any(|(_, target)| *target == dir_str) {
                    fs_config.bind_mounts.push((dir_str.clone(), dir_str));
                }
            }
        }
        // A linked worktree's Git metadata outside the workspace is never
        // granted (spec §5.4.3, "A linked Git worktree"): it is sealed
        // read-only, as in static mode, unless it lies in a home with a
        // layer; there the session commits into the layer, and the launcher
        // takes the commits back when it ends. The sandbox says which.
        if let Some(dir) = args.working_dir {
            let isolation = ah_core::repository_isolation::RepositoryIsolation::discover(dir).ok();
            let outside =
                isolation.as_ref().map(|repo| repo.metadata_outside()).unwrap_or_default();
            let mut read_only = Vec::new();
            for metadata in outside {
                let granted = fs_config
                    .bind_mounts
                    .iter()
                    .any(|(_, target)| metadata.starts_with(Path::new(target)));
                if !granted {
                    fs_config.readonly_paths.push(metadata.to_string_lossy().to_string());
                    read_only.push(metadata);
                }
            }
            if !read_only.is_empty() {
                // Empty directories (not a linked worktree): the sandbox
                // refuses the take-back and keeps the metadata read-only.
                let (git_dir, common_dir) =
                    isolation.as_ref().and_then(|repo| repo.linked_worktree()).unwrap_or_default();
                layer_config.worktree = Some(WorktreeTakeBack {
                    cwd: dir.to_path_buf(),
                    git_dir,
                    common_dir,
                    read_only,
                });
            }
        }
    }
    // Both modes name the layer root: a static launch lays no layer, but
    // hides the root and refuses a grant inside it (§5.4.3).
    sandbox = sandbox.with_home_layer(Some(layer_config));

    // Static mode seals $HOME read-only. Keep toolchains working by giving
    // their well-known cache directories an ephemeral copy-on-write overlay:
    // host contents stay readable, writes are discarded at exit and never
    // reach the host or another sandbox (spec §5.4.1 "Default tool-cache
    // overlays"). Only directories that exist are overlaid.
    if args.static_mode {
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from).filter(|h| h.is_absolute())
        {
            for dir in
                sandbox_core::policy::default_tool_cache_dirs(&home, |k| std::env::var(k).ok())
            {
                // The sandbox carries its overlays through what it hides, so a
                // cache folder in a hidden place gets none, nor does one in a
                // folder that the person hid: nobody named it. The launched
                // agent's own home needs none: it is a writable mount. An
                // overlay around a hidden place is mounted before the place is
                // covered, so it may stay.
                if crate::credentials::sandbox_hiding::tool_cache_is_hidden(
                    &dir,
                    &[args.data_source_hidden, args.blacklist],
                    args.agent_harbor_daemon_dir,
                    agent_harbor_state_root,
                ) {
                    continue;
                }
                let dir_str = dir.to_string_lossy().to_string();
                if dir.is_dir() && !fs_config.overlay_paths.contains(&dir_str) {
                    fs_config.overlay_paths.push(dir_str);
                }
            }
        }
    }

    sandbox = sandbox
        .with_filesystem(fs_config)
        .with_host_view_hidden(host_view_alone)
        .with_agent_harbor_daemon_dir(args.agent_harbor_daemon_dir.map(Path::to_path_buf));

    Ok(sandbox)
}

/// The home layer of a dynamic-mode launch (spec §5.4.3): under
/// `AH_SANDBOX_HOME_LAYER_DIR` when the launcher's environment names one,
/// else under `/var/tmp/agent-harbor-<uid>/home-layers`. A root that is a
/// link, another user's or open to others refuses the launch; one that
/// cannot hold a layer for another reason leaves the homes read-only.
#[cfg(target_os = "linux")]
pub(crate) fn home_layer_config() -> sandbox_core::process::home_layer::HomeLayerConfig {
    sandbox_core::process::home_layer::HomeLayerConfig::from_launcher_environment()
}

/// The id the Agent Harbor dev shell keys its build target by for the
/// workspace at `working_dir` (`nix/devshell.nix`): the first 16 hex digits
/// of the SHA-256 of the canonical path of the nearest directory at or
/// above it that holds an executable `scripts/rustc-workspace-wrapper.sh`.
/// `None` outside such a checkout.
#[cfg(target_os = "linux")]
fn dev_shell_workspace_id(working_dir: &Path) -> Option<String> {
    use sha2::{Digest as _, Sha256};
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::PermissionsExt as _;
    let start = std::fs::canonicalize(working_dir).ok()?;
    let root = start.ancestors().find(|dir| {
        std::fs::metadata(dir.join("scripts/rustc-workspace-wrapper.sh"))
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
    })?;
    let digest = Sha256::digest(root.as_os_str().as_bytes());
    Some(format!("{digest:x}")[..16].to_string())
}

/// The shared build caches of a dynamic-mode launch (spec §5.4.3, "The
/// shared build caches") to bind read-write: each directory of
/// [`sandbox_core::policy::shared_build_cache_dirs`] that is a real
/// directory named by its own canonical path (a bind follows links, so a
/// link would share some other directory). A missing build target is
/// created first, as the dev shell does, unless its path holds a link; a
/// missing registry is not shared. A registry comes with its Cargo home's
/// lock files ([`cargo_home_locks`]). A cache that is, or contains, a home
/// (`home` or `account_home`), or that overlaps Agent Harbor's state, is
/// never shared: the home would be writable on the host. `extra` names
/// state the environment may no longer name (the daemon directory an
/// `ah agent start` resolved before it removed `AH_HOME`); an entry that
/// is a home or holds one is left out. A cache that holds a home layer
/// root is not shared either (the launch would refuse it).
#[cfg(target_os = "linux")]
pub(crate) fn shared_build_cache_binds(
    home: &Path,
    account_home: Option<&Path>,
    working_dir: Option<&Path>,
    extra: &[PathBuf],
    env: impl Fn(&str) -> Option<String>,
) -> Vec<PathBuf> {
    use sandbox_core::policy::SharedBuildCache;
    let homes: Vec<PathBuf> =
        std::iter::once(home).chain(account_home).map(Path::to_path_buf).collect();
    let mut state = agent_harbor_state_dirs(&env);
    // A daemon directory that is a home or holds one (a daemon database at
    // `~/daemon.sqlite`) would make every cache in the home count as state:
    // such an entry is left out, as the whole-root hiding leaves it out.
    state.extend(
        extra
            .iter()
            .filter(|dir| dir.is_absolute() && !homes.iter().any(|home| home.starts_with(dir)))
            .cloned(),
    );
    let id = working_dir.and_then(dev_shell_workspace_id);
    let layer_roots = [
        home_layer_config().root,
        sandbox_core::process::home_layer::default_layer_root(nix::unistd::geteuid().as_raw()),
    ];
    let mut binds = Vec::new();
    for (cache, dir) in sandbox_core::policy::shared_build_cache_dirs(home, id.as_deref(), &env) {
        if let Some(protected) = shared_cache_overlap(&dir, &homes, &state) {
            tracing::warn!(
                dir = %dir.display(),
                protected = %protected.display(),
                "shared build cache not shared: it would make a home or Agent Harbor's state \
                 writable on the host"
            );
            continue;
        }
        // A cache that holds a home layer root would refuse the launch
        // (sandbox-core's `open_home_layer`): not shared, with a warning.
        if let Some(root) = layer_roots.iter().find(|root| {
            let resolved = std::fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
            root.starts_with(&dir)
                || root.starts_with(&resolved)
                || dir.starts_with(root)
                || resolved.starts_with(root)
        }) {
            tracing::warn!(
                dir = %dir.display(),
                root = %root.display(),
                "shared build cache not shared: it holds or lies in the home layer root, \
                 where other launches keep their layers"
            );
            continue;
        }
        if cache == SharedBuildCache::DevShellBuildTarget
            && std::fs::symlink_metadata(&dir).is_err()
        {
            if let Err(error) = create_dir_without_links(&dir) {
                tracing::warn!(
                    dir = %dir.display(),
                    %error,
                    "cannot create the shared build target"
                );
                continue;
            }
        }
        match std::fs::symlink_metadata(&dir) {
            Ok(meta)
                if meta.is_dir()
                    && std::fs::canonicalize(&dir).is_ok_and(|canonical| canonical == dir) =>
            {
                if cache == SharedBuildCache::CargoRegistries {
                    match cargo_home_locks(&dir) {
                        Ok(locks) => {
                            for lock in locks {
                                if !binds.contains(&lock) {
                                    binds.push(lock);
                                }
                            }
                        }
                        Err(error) => {
                            tracing::warn!(
                                dir = %dir.display(),
                                %error,
                                "shared build cache not shared: Cargo's locks for it cannot be \
                                 shared"
                            );
                            continue;
                        }
                    }
                }
                binds.push(dir);
            }
            Ok(_) => tracing::warn!(
                dir = %dir.display(),
                "shared build cache not shared: not a directory reachable without a symbolic link"
            ),
            Err(_) => {}
        }
    }
    binds
}

/// The lock files of the Cargo home that holds the shared directory
/// `registry` ([`sandbox_core::policy::CARGO_HOME_LOCK_FILES`]), created when
/// missing, as Cargo does. One of the user's that its owner cannot read and
/// write gets mode `0644` back: Cargo could not lock it. `Err` when one
/// cannot be created or is not a regular file.
#[cfg(target_os = "linux")]
fn cargo_home_locks(registry: &Path) -> std::io::Result<Vec<PathBuf>> {
    use std::os::fd::AsRawFd as _;
    use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _};
    let mut locks = Vec::new();
    let Some(cargo_home) = registry.parent() else {
        return Ok(locks);
    };
    for name in sandbox_core::policy::CARGO_HOME_LOCK_FILES {
        let lock = cargo_home.join(name);
        // `create_new` neither follows a link nor touches an existing file.
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&lock) {
            Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => return Err(e),
            _ => {}
        }
        // The file itself, whatever its mode, and never a link's target.
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_PATH | libc::O_NOFOLLOW)
            .open(&lock)?;
        let meta = file.metadata()?;
        if !meta.is_file() {
            return Err(std::io::Error::other(format!(
                "{} is not a regular file",
                lock.display()
            )));
        }
        if meta.uid() == nix::unistd::geteuid().as_raw() && meta.mode() & 0o600 != 0o600 {
            std::fs::set_permissions(
                format!("/proc/self/fd/{}", file.as_raw_fd()),
                std::fs::Permissions::from_mode(0o644),
            )?;
        }
        locks.push(lock);
    }
    Ok(locks)
}

/// Agent Harbor's state, credential and configuration roots, as `env`
/// names them, and the managed state root `$HOME/.agent-harbor` whether or
/// not `AH_HOME` names it: a read-write bind the launcher adds by itself (a
/// shared build cache, an agent's own directory) must not overlap one, since
/// the hide of that state carries the sandbox's binds across it.
#[cfg(target_os = "linux")]
pub(crate) fn agent_harbor_state_dirs(env: &impl Fn(&str) -> Option<String>) -> Vec<PathBuf> {
    use ah_domain_types::agent_harbor_state::{
        MANAGED_STATE_DIR_NAME, StatePlatform, agent_harbor_state_roots,
    };
    let lookup = |key: &str| env(key).map(std::ffi::OsString::from);
    let state = agent_harbor_state_roots(StatePlatform::Linux, &lookup);
    let managed = env("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute())
        .map(|home| home.join(MANAGED_STATE_DIR_NAME));
    [state.state_roots, state.credential_dirs, state.config_dirs]
        .concat()
        .into_iter()
        .chain(state.explicit_paths)
        .chain(managed)
        .collect()
}

/// The Agent Harbor state root `dir` would expose if bound read-write, by
/// the rule of the shared build caches; `None` when it exposes none.
/// `extra` adds roots `env` may no longer name (the managed state root
/// `ah agent start` resolved before it removed `AH_HOME`).
#[cfg(target_os = "linux")]
pub(crate) fn agent_harbor_state_overlap(
    dir: &Path,
    env: impl Fn(&str) -> Option<String>,
    extra: &[PathBuf],
) -> Option<PathBuf> {
    let mut state = agent_harbor_state_dirs(&env);
    state.extend(extra.iter().filter(|root| root.is_absolute()).cloned());
    shared_cache_overlap(dir, &[], &state)
}

/// The home or state directory a shared cache at `dir` would expose, if
/// any: a home that `dir` is or contains, or a state directory that `dir`
/// is, contains, or lies in. Compared as named and as resolved.
#[cfg(target_os = "linux")]
fn shared_cache_overlap(dir: &Path, homes: &[PathBuf], state: &[PathBuf]) -> Option<PathBuf> {
    let forms = |path: &Path| {
        let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        [path.to_path_buf(), resolved]
    };
    let dirs = forms(dir);
    let exposes = |protected: &Path, inside_too: bool| {
        forms(protected).iter().any(|protected| {
            dirs.iter()
                .any(|dir| protected.starts_with(dir) || (inside_too && dir.starts_with(protected)))
        })
    };
    homes
        .iter()
        .find(|home| exposes(home, false))
        .or_else(|| state.iter().find(|root| exposes(root, true)))
        .cloned()
}

/// Create `dir` and its missing parents, unless the part of its path that
/// exists holds a symbolic link: `create_dir_all` would follow it and make
/// the directory somewhere else.
#[cfg(target_os = "linux")]
fn create_dir_without_links(dir: &Path) -> std::io::Result<()> {
    let existing = dir
        .ancestors()
        .find(|path| std::fs::symlink_metadata(path).is_ok())
        .unwrap_or_else(|| Path::new("/"));
    if std::fs::canonicalize(existing)? != existing {
        return Err(std::io::Error::other(format!(
            "{} holds a symbolic link on its path",
            existing.display()
        )));
    }
    std::fs::create_dir_all(dir)
}

// Backward-compatible wrapper retained temporarily for callers; marked deprecated to encourage migration.
#[cfg(target_os = "linux")]
#[deprecated(since = "0.1.0", note = "Use create_sandbox(SandboxArgs) instead")]
#[allow(clippy::too_many_arguments)] // Deprecated function
pub fn create_sandbox_from_args(
    allow_network: bool,
    allow_containers: bool,
    allow_kvm: bool,
    seccomp: bool,
    seccomp_debug: bool,
    mount_rw: &[PathBuf],
    overlay: &[PathBuf],
    working_dir: Option<&Path>,
) -> Result<sandbox_core::Sandbox> {
    create_sandbox_from_args_with_cgroup_root(
        allow_network,
        allow_containers,
        allow_kvm,
        seccomp,
        seccomp_debug,
        mount_rw,
        overlay,
        working_dir,
        &ah_endpoint_dirs_from_env(),
        // The deprecated entry point has no grant: every directory source
        // is hidden.
        &crate::agent::data_source_grant::directory_exposure(
            &crate::data_access_cmd::configured_data_access_policy(),
            &[],
            &[],
        )?
        .hidden,
        // Nor a host view: nothing more is hidden.
        &[],
        &[],
        &[],
        acquire_delegated_cgroup_root()?,
        // The deprecated entry point has no spec: every resource key takes its
        // host-relative default.
        &resolve_sandbox_config_for_host(SandboxConfig::default(), &SandboxHostCapacity::detect()),
        SandboxMode::Dynamic,
        None,
        None,
    )
}

/// The cgroup limits of an `ah agent start` sandbox, from `resources`: the
/// `[sandbox]` settings its resolved spec lowers to
/// (`crate::sandbox_selection::lower_to_sandbox_config`), whose resource keys
/// are already resolved against the host.
#[cfg(target_os = "linux")]
fn launch_resources(
    delegated_cgroup_root: PathBuf,
    resources: &SandboxConfig,
) -> Result<CgroupConfig> {
    cgroup_config_for_limits(delegated_cgroup_root, &resources.effective_limits())
}

/// The size of a sandbox's private `/tmp` (`tmpfs-size`, `"0"` for none),
/// from `[sandbox]` settings whose resource keys are resolved against the
/// host. Each Linux launch path hands it to sandbox-core as
/// `ProcessConfig::tmpfs_size`, which sizes the mount
/// (`specs/Configuration.md` § Host-relative resource defaults).
///
/// # Errors
///
/// The settings were not resolved for this host (no `tmpfs-size`).
// Its callers, the test among them, are all Linux-only.
#[cfg(target_os = "linux")]
pub(crate) fn resolved_tmpfs_size(resources: &SandboxConfig) -> Result<String> {
    resources
        .tmpfs_size
        .clone()
        .ok_or_else(|| anyhow::anyhow!("sandbox tmpfs-size was not resolved for this host"))
}

/// Build the local namespace sandbox from an already-acquired delegated cgroup.
///
/// `ah agent start` acquires delegation before it scrubs recorder-owned
/// environment variables. Passing the root through avoids re-executing the
/// command after those values have been removed while retaining the same
/// mandatory cgroup policy as [`create_sandbox_from_args`]. For the same
/// reason it passes `agent_harbor_daemon_dir`, the daemon directory it
/// resolved before the scrub ([`SandboxArgs::agent_harbor_daemon_dir`]), and
/// `agent_harbor_state_root`, the managed state root: a tool cache that is
/// hidden in it gets no overlay.
#[cfg(target_os = "linux")]
#[allow(clippy::too_many_arguments)]
pub(crate) fn create_sandbox_from_args_with_cgroup_root(
    allow_network: bool,
    allow_containers: bool,
    allow_kvm: bool,
    seccomp: bool,
    seccomp_debug: bool,
    mount_rw: &[PathBuf],
    overlay: &[PathBuf],
    working_dir: Option<&Path>,
    ipc_endpoint_dirs: &[PathBuf],
    data_source_hidden: &[PathBuf],
    host_view_hidden: &[PathBuf],
    data_source_read_only: &[PathBuf],
    blacklist: &[PathBuf],
    delegated_cgroup_root: PathBuf,
    resources: &SandboxConfig,
    mode: SandboxMode,
    agent_harbor_daemon_dir: Option<&Path>,
    agent_harbor_state_root: Option<&Path>,
) -> Result<sandbox_core::Sandbox> {
    let cgroup = launch_resources(delegated_cgroup_root, resources)?;
    let args = SandboxArgs {
        allow_network,
        allow_containers,
        allow_kvm,
        seccomp,
        seccomp_debug,
        mount_rw,
        overlay,
        working_dir,
        cgroup,
        // The posture `ah agent start` builds. It defaults to DYNAMIC, and
        // for the reason this comment carried before it was a parameter:
        // interactive agents keep state under `$HOME`, and the dynamic
        // posture lets them (spec §5.4.1, last paragraph).
        //
        // Milestone S4 of specs/Agent-Safety-Prompts.md made it a parameter
        // because the dynamic posture does NOT remount the host's root
        // read-only, which makes the safety-prompt gate's third condition not
        // merely unmet but *unsatisfiable* there — the probe reports a
        // writable host view and every prompt parks, correctly. A session that
        // wants Agent Harbor to answer those prompts has to ask for the
        // static posture (`--sandbox-mode static`), and then live with a
        // sealed `$HOME`.
        static_mode: mode == SandboxMode::Static,
        // `ah agent start --blacklist`, a REST task's `blacklist-paths`. Hidden
        // in the static posture only, which the launcher requires for it
        // (`agent::start::sandbox_path_classes_problem`).
        blacklist,
        ipc_endpoint_dirs,
        data_source_hidden,
        host_view_hidden,
        data_source_read_only,
        agent_harbor_daemon_dir,
        allow_nested_sandbox: false,
    };
    create_sandbox_beside_state_root(args, agent_harbor_state_root)
}

/// Create a macOS sandbox configuration (returns launcher arguments)
#[cfg(target_os = "macos")]
#[derive(Debug, Clone)]
pub struct MacosSandboxArgs<'a> {
    pub allow_network: bool,
    pub mount_rw: &'a [PathBuf],
    pub working_dir: Option<&'a Path>,
}

#[cfg(target_os = "macos")]
pub fn create_macos_sandbox(args: MacosSandboxArgs) -> Result<MacosSandboxConfig> {
    // Build SBPL profile with default deny and explicit allowances
    let mut builder = SbplBuilder::new()
        .allow_read_subpath("/") // Allow reading everything (read-only baseline)
        .allow_write_subpath("/tmp") // Allow writing to temp directory (symlink)
        .allow_write_subpath("/private/tmp") // Allow writing to actual temp directory
        .harden_process_info() // Deny global process info, allow self
        // .allow_signal_same_group()  // Allow signals within same group - generates invalid SBPL
        .deny_apple_events() // Deny Apple Events
        .deny_mach_lookup() // Deny Mach service lookups
        .allow_process_fork(); // Allow spawning child processes inside sandbox

    // Add explicit write allowances
    for path in args.mount_rw {
        if let Some(path_str) = path.to_str() {
            builder = builder.allow_write_subpath(path_str);
        }
    }

    // Add working directory write allowance if specified
    if let Some(wd) = args.working_dir {
        if let Some(wd_str) = wd.to_str() {
            builder = builder.allow_write_subpath(wd_str);
        }
    }

    // Allow network if requested
    if args.allow_network {
        builder = builder.allow_network();
    }

    Ok(MacosSandboxConfig {
        sbpl_builder: builder,
        working_dir: args.working_dir.map(|p| p.to_path_buf()),
    })
}

// Backward-compatible wrapper (deprecated) to ease migration.
#[cfg(target_os = "macos")]
#[deprecated(
    since = "0.1.0",
    note = "Use create_macos_sandbox(MacosSandboxArgs) instead"
)]
#[allow(clippy::too_many_arguments)]
pub fn create_sandbox_from_args(
    allow_network: bool,
    _allow_containers: bool,
    _allow_kvm: bool,
    _seccomp: bool,
    _seccomp_debug: bool,
    mount_rw: &[PathBuf],
    _overlay: &[PathBuf],
    working_dir: Option<&Path>,
) -> Result<MacosSandboxConfig> {
    create_macos_sandbox(MacosSandboxArgs {
        allow_network,
        mount_rw,
        working_dir,
    })
}

/// SDS5: the main REST port of this user's running daemon, from its PID file,
/// for the macOS Seatbelt carve-out that keeps a network-enabled sandbox off
/// it. `None` when no daemon advertises a REST endpoint.
#[cfg(target_os = "macos")]
fn running_daemon_rest_port() -> Option<u16> {
    let pid_file = crate::daemon::resolve_active_pid_file_path();
    let pid = ah_server::pidfile::read_pid_file(&pid_file).ok()?;
    pid.rest.map(|rest| rest.port).filter(|port| *port != 0)
}

/// The Keychains directories of the user this process runs as, as Seatbelt
/// must name them ([`seatbelt_path_forms`]): the account's home from the
/// password database, and `HOME` when that is another directory.
///
/// The account's home comes first because the Keychain belongs to the
/// account, not to `HOME`: `ah agent start` may run with an isolated `HOME`
/// (its tests do), and a deny of that `HOME`'s Keychains would leave the
/// real ones readable. `HOME`'s is kept as well, since the Keychain client
/// resolves `~/Library/Keychains` through it.
#[cfg(target_os = "macos")]
pub(crate) fn user_keychain_directories() -> Vec<PathBuf> {
    let mut homes: Vec<PathBuf> = Vec::new();
    match nix::unistd::User::from_uid(nix::unistd::getuid()) {
        Ok(Some(user)) if user.dir.is_absolute() => homes.push(user.dir),
        other => tracing::warn!(
            result = ?other.map(|user| user.map(|user| user.dir)),
            "no home for this account in the password database; the sandbox denies only HOME's Keychains"
        ),
    }
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        if home.is_absolute() && !homes.contains(&home) {
            homes.push(home);
        }
    }
    let mut out: Vec<PathBuf> = Vec::new();
    for home in homes {
        for form in seatbelt_path_forms(&home.join("Library").join("Keychains")) {
            if !out.contains(&form) {
                out.push(form);
            }
        }
    }
    out
}

/// Configure a macOS launcher with standard sandbox rules.
///
/// # Arguments
///
/// * `extra_exec_allowlist` - Additional directories to allow binary execution from.
///   Use this for development-environment-specific paths like `target/debug/deps` that
///   should not be hardcoded in production code. In tests, pass the shim library's
///   parent directory here.
#[cfg(target_os = "macos")]
#[allow(clippy::too_many_arguments)]
pub fn configure_macos_launcher(
    command: Vec<String>,
    allow_network: bool,
    working_dir: Option<&std::path::Path>,
    root: Option<&std::path::Path>,
    mount_rw: &[PathBuf],
    mmap_exec_policy: ah_macos_launcher::MmapExecPolicy,
    mmap_exec_allowlist: &[String],
    extra_allow_rw: &[PathBuf],
    unix_connect_paths: &[PathBuf],
    extra_exec_allowlist: &[PathBuf],
) -> ah_macos_launcher::LauncherConfig {
    use ah_macos_launcher::LauncherConfig;

    // Extract program path before moving command into config.
    // We need this to add the program's directory to the exec allowlist.
    let program_path = command.first().map(std::path::PathBuf::from);

    let mut config = LauncherConfig::new(command)
        .allow_network(allow_network)
        .harden_process(true)
        .mmap_exec_policy(mmap_exec_policy)
        // Needed for AF_UNIX socket metadata access used by the interpose daemon handshake.
        .allow_file_map()
        // MACSB-AREQ5: the workload inherits this process's standard
        // streams, and with them its terminal; without this an interactive
        // agent cannot set raw mode, and its terminal echoes what is typed.
        .allow_inherited_terminal();

    // SEC-498: a desktop session's Appium server, and the WebDriverAgent the Mac2
    // driver starts, drive the operator's login session. Appium admits only
    // callers that know its secret base path, but a workload of the same uid
    // may be able to read that from the session registry, and WebDriverAgent
    // has no secret at all. With the network allowed, Seatbelt would let the
    // workload reach every loopback port, so their ports — a fixed range,
    // denied whole, so a session started after this launch is covered too —
    // are denied here, for every profile this function builds (`ah sandbox`
    // and `ah <agent>` alike). With the network denied they were never
    // reachable.
    if allow_network {
        for port in crate::use_cmd::desktop::appium_server::sandbox_denied_loopback_ports() {
            config = config.deny_loopback_tcp_port(port);
        }
    }

    if let Some(root) = root {
        let root_string = root.to_string_lossy().to_string();
        // Scope read/write to the chroot root rather than "/".
        config = config
            .root(root_string.clone())
            .workdir("/".to_string())
            .allow_read(root_string.clone())
            .allow_write(root_string.clone());
    }

    // Add working directory allowance if specified.
    // We canonicalize the path to resolve symlinks (e.g., /var -> /private/var on macOS).
    // This is essential because Seatbelt uses the actual filesystem path for access control.
    if let Some(wd) = working_dir {
        // Use canonicalize to resolve symlinks (e.g., /var/folders -> /private/var/folders)
        let canonical_wd = wd.canonicalize().unwrap_or_else(|_| wd.to_path_buf());
        let wd_string = canonical_wd.to_string_lossy().to_string();
        tracing::debug!(
            "configure_macos_launcher: working_dir canonical path: {} (original: {:?})",
            wd_string,
            wd
        );
        config = config
            .workdir(wd_string.clone())
            .allow_write(wd_string.clone())
            .allow_exec(wd_string.clone());
        // Also allow the original path in case the agent uses it directly
        let original_wd_string = wd.to_string_lossy().to_string();
        if original_wd_string != wd_string {
            config = config.allow_write(original_wd_string.clone()).allow_exec(original_wd_string);
        }
    }

    // Add explicit read/write allowances for runtime/socket paths needed by the shim
    for p in extra_allow_rw {
        if let Some(p_str) = p.to_str() {
            config = config.allow_read(p_str).allow_write(p_str).allow_exec(p_str);
        }
        if let Ok(canonical) = p.canonicalize() {
            if canonical != *p {
                if let Some(p_str) = canonical.to_str() {
                    config = config.allow_read(p_str).allow_write(p_str).allow_exec(p_str);
                }
            }
        }
    }

    // Add basic read/write/exec allowances
    config = config
        .allow_read("/")
        .allow_write("/tmp")
        .allow_write("/private/tmp")
        // TempDir::new() on macOS creates directories in /var/folders, not /tmp.
        // We need to allow write access to this directory for command tracing
        // and other internal operations that use temp directories.
        .allow_write("/var/folders")
        .allow_write("/private/var/folders")
        // Allow writes to /dev so basic shell I/O (>/dev/null redirection,
        // `cat ... > /dev/tty`, openpty etc.) does not fail with EPERM
        // inside the sandbox. Without this every wrapper script that uses
        // `command -v foo >/dev/null 2>&1` — i.e. almost every build script
        // — exits before its first real command runs.
        .allow_write("/dev")
        .allow_exec("/bin")
        .allow_exec("/usr/bin")
        .allow_exec("/usr/local/bin")
        .allow_exec("/usr/lib")
        .allow_exec("/System/Library");

    // Add macOS log directory allowance (~/Library/Logs/)
    // This is required for agent-harbor logging initialization which writes to
    // ~/Library/Logs/agent-harbor.log by default.
    if let Some(home) = dirs::home_dir() {
        let logs_dir = home.join("Library").join("Logs");
        // Canonicalize to resolve /var -> /private/var symlinks if needed
        let canonical_logs = logs_dir.canonicalize().unwrap_or(logs_dir);
        if let Some(logs_str) = canonical_logs.to_str() {
            tracing::debug!(
                "configure_macos_launcher: adding logs directory allowlist: {}",
                logs_str
            );
            config = config.allow_write(logs_str);
        }

        // No write allowance for `~/Library/Application Support/agent-harbor`:
        // that is Agent Harbor's own state root, which every profile hides
        // (`specs/Sandboxing/Local-Sandboxing-on-macOS.md` §5.2). What a
        // sandboxed workload legitimately writes there — the agent's managed
        // HOME, the session's capture output — is granted by its exact path
        // by the arm that launches it.
    }

    // The user's Keychains (SDS-AREQ16, `specs/Sensitive-Data-Sources.md`):
    // the daemon key and the other Agent Harbor secrets are items of the
    // file-based login Keychain, which a workload could otherwise read
    // through `security` or `ah` itself under the `allow_read("/")` above
    // (measured 2026-12-01: an `ah agent start` workload with the network
    // allowed read a throw-away item). Denying the directory refuses the
    // Keychain client the file, whichever Mach services the profile allows.
    for keychains in user_keychain_directories() {
        config = config.deny_read(keychains.to_string_lossy().into_owned());
    }

    // Add Nix store allowance if it exists (needed for dev environments)
    if std::path::Path::new("/nix/store").exists() {
        config = config.allow_exec("/nix/store");
    }

    // Add the command's directory to exec allowlist.
    // This is essential for running binaries that aren't in standard system paths,
    // such as Cargo target/debug builds, custom agent binaries, etc.
    // Without this, the sandbox will block execv with EPERM.
    if let Some(ref prog_path) = program_path {
        tracing::debug!(
            "configure_macos_launcher: program_path = {:?}, is_absolute = {}",
            prog_path,
            prog_path.is_absolute()
        );
        // If the program is an absolute path, add its directory to exec allowlist
        if prog_path.is_absolute() {
            if let Some(program_dir) = prog_path.parent() {
                if let Some(dir_str) = program_dir.to_str() {
                    tracing::debug!(
                        "configure_macos_launcher: adding exec allowlist: {}",
                        dir_str
                    );
                    config = config.allow_exec(dir_str);
                }
            }
        }
        // Also try to resolve relative paths or PATH-based commands
        if let Ok(resolved) = std::fs::canonicalize(prog_path) {
            if let Some(resolved_dir) = resolved.parent() {
                if let Some(dir_str) = resolved_dir.to_str() {
                    tracing::debug!(
                        "configure_macos_launcher: adding resolved exec allowlist: {}",
                        dir_str
                    );
                    config = config.allow_exec(dir_str);
                }
            }
        }
    } else {
        tracing::warn!("configure_macos_launcher: program_path is None!");
    }

    // Add Python and related paths if available (useful for Python-based agents)
    if let Ok(python_path) = std::env::var("PYTHON") {
        if let Some(parent) = std::path::Path::new(&python_path).parent() {
            if let Some(parent_str) = parent.to_str() {
                config = config.allow_exec(parent_str);
            }
        }
    }

    // Add extra writable mounts
    for path in mount_rw {
        if let Some(path_str) = path.to_str() {
            config = config.allow_write(path_str).allow_exec(path_str);
        }
    }

    for socket_path in unix_connect_paths {
        if let Some(sock_str) = socket_path.to_str() {
            config = config.allow_unix_socket(sock_str);
        }
    }

    // No AF_UNIX allowance for whole directories: `allow_unix_socket` emits
    // `(remote unix-socket (path …))`, which matches the one path it names,
    // so a directory such as `/tmp` matched no socket beneath it and the
    // allowances that used to be here admitted nothing. A subpath form would
    // admit every socket under the shared temporary roots (another user's
    // agent sockets included), so each socket a launch needs is named by its
    // exact path in `unix_connect_paths` instead
    // (issue `2026-10-26-seatbelt-unix-socket-allowances-are-overridden-by-the-later-network-deny`,
    // closed).

    // Add extra exec allowlist paths (e.g., for development environments or test shims).
    // These are typically paths like target/debug/deps that are needed for shim libraries
    // but should not be hardcoded in production code.
    for path in extra_exec_allowlist {
        if let Some(path_str) = path.to_str() {
            tracing::debug!(
                "configure_macos_launcher: adding extra exec allowlist: {}",
                path_str
            );
            config = config.allow_exec(path_str);
        }
    }

    if let ah_macos_launcher::MmapExecPolicy::DenyWithAllowlist = mmap_exec_policy {
        config = config.mmap_exec_allowlist(mmap_exec_allowlist.iter().cloned());
    }

    config
}

/// The directories a macOS-sandboxed launch of `agent` must be allowed to
/// `exec` from besides the launched program's own: the agent executable's,
/// because the launched program is often one of Agent Harbor's wrappers
/// (the prompt-stdin `sh`, the request-capture wrapper) rather than the agent
/// itself; and the running `ah`'s, where those wrappers (`llm-api-proxy`)
/// live and from which the agent runs `ah` itself (`ah agent issue …`,
/// sub-sessions). `specs/CLI/direct-launchers.md`, responsibility 3: the
/// default sandbox is meant to let the agent run.
///
/// The agent executable is the one the launch resolves
/// (`ah_agents::binary_resolver`, from the override variable, the user's
/// preferred directories and `PATH`), found without running anything; for an
/// agent whose launch ranks several `PATH` candidates by running them
/// (Codex), every candidate's directory. Each directory is given as found
/// and canonical (Seatbelt matches the resolved path, and a symlinked install
/// such as Claude Code's native `~/.local/bin/claude` lives elsewhere).
#[cfg(target_os = "macos")]
pub(crate) fn agent_exec_dirs(agent: ah_domain_types::AgentSoftware) -> Vec<PathBuf> {
    use ah_agents::binary_resolver as resolver;
    let mut executables: Vec<PathBuf> = Vec::new();
    if let Some(resolution) = resolver::launch_resolution(agent) {
        let path = std::env::var_os("PATH");
        if let Some(found) = resolver::resolve_launch_executable_without_running(
            &resolution,
            std::env::var_os(resolution.override_env_var),
            ah_core::resolve_real_user_home(),
            path.clone(),
        ) {
            executables.push(found);
        }
        if resolver::ranks_path_candidates_by_running(&resolution) {
            executables.extend(resolver::path_candidates_without_running(&resolution, path));
        }
    }
    if let Ok(current) = std::env::current_exe() {
        executables.push(current);
    }
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut push = |dir: &Path| {
        if dir.is_absolute() && dir != Path::new("/") && !dirs.iter().any(|known| known == dir) {
            dirs.push(dir.to_path_buf());
        }
    };
    for executable in &executables {
        if let Some(dir) = executable.parent() {
            push(dir);
        }
        if let Some(dir) = executable.canonicalize().ok().as_deref().and_then(Path::parent) {
            push(dir);
        }
    }
    dirs
}

/// Agent Harbor's own state that a macOS `ah <agent>` profile hides
/// (`specs/Sandboxing/Local-Sandboxing-on-macOS.md` §5.2): the sensitive set
/// of [`ah_domain_types::agent_harbor_state`] for this process's environment
/// (`AH_HOME`, `AH_DAEMON_DB_PATH`, the platform state root
/// `~/Library/Application Support/agent-harbor`, the credential directories,
/// the existing per-worktree subdirectories of development builds, and the
/// mail and chat clients' stores), plus the entries of the state roots this
/// very process resolves — [`ah_domain_types::ah_state_base_dir`] and the
/// directory of [`ah_local_db::Database::default_daemon_path`], which carry
/// this build's development-channel worktree suffix even before anything is
/// created there — and each database in `databases` (the session's), with
/// its SQLite companions and the entries beside it.
///
/// Each path is given as named and, when that differs, in its canonical form
/// (the longest existing ancestor resolved): Seatbelt matches the resolved
/// path, so a deny of `/var/folders/…` alone would not cover
/// `/private/var/folders/…`. A path that resolves through a symbolic link is
/// denied at its target within the limits of [`seatbelt_hide_forms`], so a
/// link to a directory the session needs (a home, the working directory, a
/// system directory) refuses the start instead of denying that directory.
///
/// Must be called before `ah agent start` scrubs `AH_HOME` and
/// `AH_DAEMON_DB_PATH` from this process, since every location is resolved
/// from them: `ah agent start` calls it inside
/// `scrub_internal_env_vars_after`, which runs it first.
#[cfg(target_os = "macos")]
pub(crate) fn agent_harbor_hidden_state_paths(databases: &[PathBuf]) -> Result<Vec<PathBuf>> {
    use ah_domain_types::agent_harbor_state::{
        StatePlatform, daemon_endpoints_of_state_root, entries_of_state_root,
        host_agent_harbor_sensitive_paths,
    };
    let mut named = host_agent_harbor_sensitive_paths();
    let mut roots: Vec<PathBuf> = Vec::new();
    roots.extend(ah_domain_types::ah_state_base_dir());
    let mut all_databases: Vec<PathBuf> = databases.to_vec();
    all_databases.extend(ah_local_db::Database::default_daemon_path().ok());
    for database in &all_databases {
        if let Some(name) = database.file_name().map(|name| name.to_string_lossy().into_owned()) {
            named.push(database.clone());
            for suffix in ["-wal", "-shm", "-journal"] {
                named.push(database.with_file_name(format!("{name}{suffix}")));
            }
        }
        roots.extend(database.parent().map(Path::to_path_buf));
    }
    for root in &roots {
        named.extend(entries_of_state_root(root));
        // The daemon's control and ACP sockets and PID file (SDS1, note of
        // 2026-11-25).
        named.extend(daemon_endpoints_of_state_root(StatePlatform::MacOs, root));
    }
    let account_home = ah_domain_types::agent_harbor_state::account_home_for_launch()?;
    let mut keep = ah_domain_types::agent_harbor_state::homes_to_hide_in(
        &|key| std::env::var_os(key),
        account_home.as_deref(),
    );
    keep.extend(std::env::current_dir().ok());
    let mut out: Vec<PathBuf> = Vec::new();
    for path in named.into_iter().filter(|path| path.is_absolute()) {
        for form in seatbelt_hide_forms(&path, &keep)? {
            if !out.contains(&form) {
                out.push(form);
            }
        }
    }
    Ok(out)
}

/// The credential directories and files the macOS `ah sandbox` profile
/// denies in each home (`HOME` and the account's own home), relative to it.
#[cfg(target_os = "macos")]
const MACOS_SENSITIVE_HOME_PATHS: [&str; 8] = [
    ".ssh",
    ".gnupg",
    ".aws",
    ".config/gcloud",
    ".azure",
    ".kube",
    ".npmrc",
    ".docker",
];

/// The Seatbelt deny forms of one hidden path: [`seatbelt_path_forms`], and
/// for a path that resolves through a symbolic link its target too, since
/// Seatbelt matches the resolved path and a rule on the link alone covers
/// nothing. The limits are those of
/// [`ah_domain_types::agent_harbor_state::resolve_hide_entry`]: a link that
/// resolves nowhere keeps only its own name denied (logged); a target in the
/// Nix store, readable by every user anyway, is not denied (logged at debug
/// level); a target that is, or contains, a directory in `keep` or a system
/// directory refuses the start with a message naming the link.
#[cfg(target_os = "macos")]
pub(crate) fn seatbelt_hide_forms(path: &Path, keep: &[PathBuf]) -> Result<Vec<PathBuf>> {
    use ah_domain_types::agent_harbor_state::{HideEntry, resolve_hide_entry};
    match resolve_hide_entry(path, keep) {
        HideEntry::Absent | HideEntry::Plain(_) | HideEntry::OwnEntry { .. } => {
            Ok(seatbelt_path_forms(path))
        }
        HideEntry::Target { path, target } => {
            let mut forms = seatbelt_path_forms(&path);
            if !forms.contains(&target) {
                forms.push(target);
            }
            Ok(forms)
        }
        HideEntry::Dangling(path) => {
            tracing::warn!(
                path = %path.display(),
                "hidden path is a symbolic link that resolves nowhere (dangling or a loop): \
                 only its own name is denied"
            );
            Ok(vec![path])
        }
        HideEntry::WorldReadable { path, target } => {
            tracing::debug!(
                path = %path.display(),
                target = %target.display(),
                "hidden path resolves into the Nix store, readable by every user: its target \
                 is left in view"
            );
            Ok(vec![path])
        }
        HideEntry::Refused(why) => anyhow::bail!(why),
    }
}

/// `path` and, when it differs, the path Seatbelt sees for it: its longest
/// existing ancestor canonicalized, with the rest appended (the entry itself
/// may not exist yet; a rule on it still covers it once created).
#[cfg(target_os = "macos")]
pub(crate) fn seatbelt_path_forms(path: &Path) -> Vec<PathBuf> {
    let mut forms = vec![path.to_path_buf()];
    let mut rest: Vec<&std::ffi::OsStr> = Vec::new();
    let mut existing = path;
    loop {
        if let Ok(canonical) = existing.canonicalize() {
            let resolved = rest.iter().rev().fold(canonical, |acc, part| acc.join(part));
            if resolved != path {
                forms.push(resolved);
            }
            break;
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name);
                existing = parent;
            }
            _ => break,
        }
    }
    forms
}

/// Discover a SIP-safe tools directory for sandbox PATH overrides: the
/// drop-in replacements for the protected system binaries, found as every
/// launcher finds them (`exec_image_compat::sandbox_tools_dir`: the
/// `AH_SANDBOX_TOOLS_DIR` variable, an app bundle's own directory, the
/// directory compiled into this build).
#[cfg(target_os = "macos")]
pub(crate) fn discover_sandbox_tools_dir() -> Option<PathBuf> {
    if let Some(dir) = exec_image_compat::sandbox_tools_dir() {
        tracing::debug!(sandbox_tools_dir = %dir.display(), "Discovered sandbox-tools");
        return Some(dir);
    }

    // Fallback for a binary built with `cargo build --release` and run without
    // AH_SANDBOX_TOOLS_DIR (a release build compiles no default in): a
    // nix-store sandbox-tools package, if the host has one.
    exec_image_compat::nix_store_sandbox_tools_dir()
}

/// Resolve the executable path of `candidate` using the provided PATH string.
#[cfg(target_os = "macos")]
fn resolve_command_path(candidate: &str, path_var: &str) -> Option<PathBuf> {
    if candidate.contains('/') {
        return Some(PathBuf::from(candidate));
    }

    for dir in path_var.split(':').filter(|s| !s.is_empty()) {
        let cand = PathBuf::from(dir).join(candidate);
        if is_executable_file(&cand) {
            return Some(cand);
        }
    }
    None
}

#[cfg(target_os = "macos")]
fn is_executable_file(path: &Path) -> bool {
    if let Ok(meta) = std::fs::metadata(path) {
        if !meta.is_file() {
            return false;
        }
        use std::os::unix::fs::PermissionsExt;
        return meta.permissions().mode() & 0o111 != 0;
    }
    false
}

#[cfg(target_os = "macos")]
fn common_prefix_path(a: &Path, b: &Path) -> PathBuf {
    let mut prefix = PathBuf::new();
    for (comp_a, comp_b) in a.components().zip(b.components()) {
        if comp_a == comp_b {
            prefix.push(comp_a.as_os_str());
        } else {
            break;
        }
    }

    if prefix.as_os_str().is_empty() {
        PathBuf::from("/")
    } else {
        prefix
    }
}

#[cfg(target_os = "macos")]
#[allow(dead_code)]
struct SessionServer {
    _tmpdir: tempfile::TempDir,
    socket_path: PathBuf,
    /// What the daemon's side of the session reports: that it attached, the
    /// workload's exit status, or that it went away without one.
    events_rx: std::sync::mpsc::Receiver<SessionEvent>,
    /// The accept loop. Never joined: it serves followers for as long as
    /// this process lives, so joining it would block forever.
    handle: std::thread::JoinHandle<()>,
    tx: std::sync::mpsc::Sender<ah_core::task_manager_wire::TaskManagerMessage>,
    followers: std::sync::Arc<std::sync::Mutex<Vec<std::os::unix::net::UnixStream>>>,
    backlog: std::sync::Arc<std::sync::Mutex<Vec<Vec<u8>>>>,
}

/// What the session socket learns about a daemon-launched workload
/// (`specs/Sandboxing/Local-Sandboxing-on-macOS.md` §15, step 8: the daemon
/// reports the exit status over the session socket, not in its reply to the
/// launch request).
#[cfg(target_os = "macos")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionEvent {
    /// The daemon connected (the first connection is always the daemon's).
    DaemonAttached,
    /// The workload exited with this status (`ExitStatus` frame).
    Exited(i32),
    /// The daemon's connection closed before it sent an `ExitStatus` frame.
    DaemonDetached,
}

/// How long the daemon has, after accepting a launch, to attach to the
/// session socket. The daemon connects right after it spawned the workload
/// and kills the workload when it cannot, so this bounds only a daemon that
/// accepted and then vanished. It never bounds the workload's run.
#[cfg(target_os = "macos")]
const DAEMON_SESSION_ATTACH_BOUND: std::time::Duration = std::time::Duration::from_secs(10);

#[cfg(target_os = "macos")]
#[derive(Clone)]
struct SessionSender {
    tx: std::sync::mpsc::Sender<ah_core::task_manager_wire::TaskManagerMessage>,
}

#[cfg(target_os = "macos")]
impl SessionSender {
    fn send(&self, msg: ah_core::task_manager_wire::TaskManagerMessage) {
        let _ = self.tx.send(msg);
    }
}

#[cfg(target_os = "macos")]
fn current_winsize() -> Option<(u16, u16)> {
    use std::mem::MaybeUninit;

    let mut ws = MaybeUninit::<libc::winsize>::zeroed();
    // Safety: ioctl fills the winsize struct when the call succeeds.
    let rc = unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, ws.as_mut_ptr()) };
    if rc == 0 {
        let ws = unsafe { ws.assume_init() };
        if ws.ws_col > 0 && ws.ws_row > 0 {
            return Some((ws.ws_col, ws.ws_row));
        }
    }
    None
}

/// Run the sandboxed command with the local launcher. The launcher applies
/// the Seatbelt profile and `exec`s the command over this process
/// (`ah_macos_launcher::launch_in_sandbox`, which does not return on
/// success); a launch that has work to do after the command ends
/// (`outlives_command`: removing the Git worktree it prepared, or its
/// private temporary directory) runs the command as its stand-in instead,
/// under the same profile ([`run_seatbelt_stand_in`]), and reports its
/// failure the way the Linux launch reports a failed command — the same
/// trade `ah agent start` made for its plain launch
/// (`run_prepared_command_and_exit`).
///
/// A configuration with a root (the privileged launcher's chroot) cannot be
/// run as a child; it keeps the `exec`, and its worktree, like every other
/// provider's workspace, is removed by the explicit cleanup only when the
/// launcher returns.
#[cfg(target_os = "macos")]
async fn launch_locally(
    config: ah_macos_launcher::LauncherConfig,
    outlives_command: bool,
) -> Result<()> {
    if !outlives_command || config.root.is_some() {
        return ah_macos_launcher::launch_in_sandbox(config);
    }
    let status = run_seatbelt_stand_in(config, &[]).await?;
    if status.success() {
        Ok(())
    } else {
        Err(SandboxCommandFailed::from_status(status).into())
    }
}

/// Run `config`'s command under its Seatbelt profile as a child of this
/// process (`ah_macos_launcher::stand_in_command`) and wait for it, for a
/// launcher that has work to do once the command ends (removing the Git
/// worktree or the launch's private temporary directory it prepared).
///
/// This process stays the launcher its callers know: it forwards a `SIGHUP`
/// or `SIGTERM` addressed to it to the command and survives a `SIGINT`
/// (Ctrl-C reaches the command through the terminal's foreground process
/// group, which the command shares with this process; a second copy would
/// turn one Ctrl-C into two). The command inherits this process's standard
/// streams and environment, and each of `inherited_fds` at the descriptor
/// number paired with it (the capture wrapper's loopback listener,
/// MACSB-AREQ2); every other descriptor of this process is close-on-exec. A
/// configuration with a root cannot run this way (`stand_in_command`
/// refuses it).
#[cfg(target_os = "macos")]
pub(crate) async fn run_seatbelt_stand_in(
    config: ah_macos_launcher::LauncherConfig,
    inherited_fds: &[(std::os::fd::BorrowedFd<'_>, i32)],
) -> Result<std::process::ExitStatus> {
    use std::os::fd::AsRawFd as _;
    use std::os::unix::process::CommandExt as _;
    let mut command = ah_macos_launcher::stand_in_command(config)
        .context("failed to prepare the sandboxed command")?;
    let mappings: Vec<(i32, i32)> =
        inherited_fds.iter().map(|(fd, target)| (fd.as_raw_fd(), *target)).collect();
    if !mappings.is_empty() {
        // SAFETY: the closure runs in the forked child before `exec` and
        // calls only async-signal-safe functions (`dup2`, `fcntl`); the
        // descriptors it reads stay open in this process until the child
        // has been spawned (the caller borrows them for this call).
        unsafe {
            command.pre_exec(move || {
                for &(source, target) in &mappings {
                    if source == target {
                        let flags = libc::fcntl(target, libc::F_GETFD);
                        if flags < 0
                            || libc::fcntl(target, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0
                        {
                            return Err(std::io::Error::last_os_error());
                        }
                    } else if libc::dup2(source, target) < 0 {
                        // `dup2` leaves the new descriptor without
                        // close-on-exec, so the command inherits it.
                        return Err(std::io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
    }
    // The forwarder is registered before the command is spawned, so a
    // `SIGHUP`/`SIGTERM` that arrives while it starts is held and passed on
    // once its PID is known instead of taking the default action and ending
    // this process (and with it the clean-up it stands in for). The guard is
    // dropped on every way out of this function — the command's end, a
    // failed spawn or wait, and a caller that drops this future — and
    // dropping it unregisters the handlers and joins the thread, so nothing
    // is left forwarding to a PID that is no longer this command's.
    let target = std::sync::Arc::new(std::sync::Mutex::new(StandInTarget::default()));
    let forwarder_target = std::sync::Arc::clone(&target);
    let _forwarding = SignalForwarder::start(
        "ah-stand-in-signals",
        &[SIGHUP, SIGINT, SIGTERM],
        move |signal| {
            if signal == SIGINT {
                return;
            }
            forwarder_target
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .deliver(signal);
        },
    )
    .context("failed to install the stand-in's signal handlers")?;
    let mut child = tokio::process::Command::from(command)
        .spawn()
        .context("failed to spawn the sandboxed command")?;
    if let Some(pid) = child.id() {
        target
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .spawned(pid as libc::pid_t);
    }
    child.wait().await.context("failed to wait for the sandboxed command")
}

/// Where the stand-in's forwarder sends a signal: the command, once it has
/// been spawned; until then the signal is held ([`run_seatbelt_stand_in`]).
#[cfg(target_os = "macos")]
#[derive(Debug, Default)]
struct StandInTarget {
    /// The command's PID, once spawned.
    pid: Option<libc::pid_t>,
    /// The last signal that arrived before the command existed.
    pending: Option<libc::c_int>,
}

#[cfg(target_os = "macos")]
impl StandInTarget {
    /// Pass `signal` on to the command, or hold it until it is spawned.
    fn deliver(&mut self, signal: libc::c_int) {
        match self.pid {
            // SAFETY: a plain signal to the child this launch spawned, which
            // the stand-in has not reaped (it is still waiting for it while
            // the forwarder that calls this is registered).
            Some(pid) => unsafe {
                libc::kill(pid, signal);
            },
            None => self.pending = Some(signal),
        }
    }

    /// The command is `pid`: deliver the signal held for it, if any.
    fn spawned(&mut self, pid: libc::pid_t) {
        self.pid = Some(pid);
        if let Some(signal) = self.pending.take() {
            self.deliver(signal);
        }
    }
}

/// A thread that runs `on_signal` for each of a set of signals this process
/// receives, for as long as the guard lives (`signal_hook`'s iterator).
///
/// Dropping the guard closes the iterator, joins the thread and unregisters
/// the handlers, so a launch that forwarded signals to its workload stops
/// doing so once the workload has ended, whichever way the launch returns.
/// After that the signals are ignored by this process rather than taking
/// their default action: `signal-hook` keeps its handler installed with no
/// action left (`signal_hook::low_level::unregister`, "Warning").
#[cfg(target_os = "macos")]
struct SignalForwarder {
    handle: signal_hook::iterator::Handle,
    thread: Option<std::thread::JoinHandle<()>>,
}

#[cfg(target_os = "macos")]
impl SignalForwarder {
    /// Register `signals` and start the thread (named `name`) that runs
    /// `on_signal` for each delivery.
    fn start(
        name: &str,
        signals: &[libc::c_int],
        mut on_signal: impl FnMut(libc::c_int) + Send + 'static,
    ) -> std::io::Result<Self> {
        let mut signals = Signals::new(signals)?;
        let handle = signals.handle();
        // A failed spawn drops `signals` with the closure, and `handle`
        // below, which unregisters the handlers again.
        let thread = std::thread::Builder::new().name(name.to_owned()).spawn(move || {
            for signal in signals.forever() {
                on_signal(signal);
            }
        })?;
        Ok(Self {
            handle,
            thread: Some(thread),
        })
    }
}

#[cfg(target_os = "macos")]
impl Drop for SignalForwarder {
    fn drop(&mut self) {
        // `close` ends `forever()`; the handlers are unregistered once the
        // thread's `Signals` and this guard's `handle` are both dropped.
        self.handle.close();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Forward `SIGINT`, `SIGTERM` and `SIGQUIT` to the daemon-launched
/// workload over its session, while the returned guard lives (`None` when the
/// handlers could not be installed, which leaves the signals' defaults).
#[cfg(target_os = "macos")]
fn spawn_signal_forwarder(sender: SessionSender) -> Option<SignalForwarder> {
    SignalForwarder::start(
        "ah-sandbox-session-signals",
        &[SIGINT, SIGTERM, SIGQUIT],
        move |signal| {
            sender.send(ah_core::task_manager_wire::TaskManagerMessage::Signal(
                signal as u32,
            ));
        },
    )
    .inspect_err(|error| {
        tracing::warn!(error = %error, "could not forward signals to the daemon-launched command");
    })
    .ok()
}

/// Forward this terminal's size to the daemon-launched workload over its
/// session: once now, and on every `SIGWINCH` while the returned guard lives.
#[cfg(target_os = "macos")]
fn spawn_resize_forwarder(sender: SessionSender) -> Option<SignalForwarder> {
    // Send an initial size eagerly so the daemon can configure the PTY.
    if let Some((cols, rows)) = current_winsize() {
        sender.send(ah_core::task_manager_wire::TaskManagerMessage::PtyResize((
            cols, rows,
        )));
    }

    SignalForwarder::start("ah-sandbox-session-resize", &[SIGWINCH], move |_| {
        if let Some((cols, rows)) = current_winsize() {
            sender.send(ah_core::task_manager_wire::TaskManagerMessage::PtyResize((
                cols, rows,
            )));
        }
    })
    .inspect_err(|error| {
        tracing::warn!(error = %error, "could not forward terminal resizes to the daemon-launched command");
    })
    .ok()
}

#[cfg(target_os = "macos")]
impl SessionServer {
    fn start() -> Result<Self> {
        use std::os::unix::net::UnixListener;
        let tmpdir = tempfile::tempdir().context("session socket tempdir")?;
        let socket_path = tmpdir.path().join("session.sock");
        let listener = UnixListener::bind(&socket_path).context("bind session socket")?;
        let (tx, rx) = std::sync::mpsc::channel::<SessionEvent>();
        let (msg_tx, msg_rx) =
            std::sync::mpsc::channel::<ah_core::task_manager_wire::TaskManagerMessage>();
        let followers = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let backlog: std::sync::Arc<std::sync::Mutex<Vec<Vec<u8>>>> =
            std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));

        let followers_for_return = followers.clone();
        let backlog_for_return = backlog.clone();
        let handle = std::thread::spawn(move || {
            use std::io::Write;
            // First connection is the daemon (producer); additional connections are followers.
            let mut daemon_writer: Option<std::os::unix::net::UnixStream> = None;
            // Single receiver consumed once daemon connects.
            let mut ctrl_rx = Some(msg_rx);
            while let Ok((mut stream, _)) = listener.accept() {
                let mut is_daemon = false;
                if daemon_writer.is_none() {
                    // Treat first connector as daemon.
                    is_daemon = true;
                    let _ = tx.send(SessionEvent::DaemonAttached);
                    daemon_writer = stream.try_clone().ok();
                    if let (Some(mut writer_stream), Some(rx_inner)) = (
                        daemon_writer.as_ref().and_then(|w| w.try_clone().ok()),
                        ctrl_rx.take(),
                    ) {
                        std::thread::spawn(move || {
                            while let Ok(msg) = rx_inner.recv() {
                                let framed = msg.to_length_prefixed_bytes();
                                if writer_stream.write_all(&framed).is_err() {
                                    break;
                                }
                            }
                        });
                    }
                }

                // If this is a follower, send backlog immediately.
                if !is_daemon {
                    if let Ok(guard) = backlog.lock() {
                        for frame in guard.iter() {
                            let _ = stream.write_all(frame);
                        }
                    }
                    followers.lock().unwrap().push(stream.try_clone().expect("clone follower"));
                }

                // Reader loop for this stream.
                let followers_ref = followers.clone();
                let backlog_ref = backlog.clone();
                let tx_exit = tx.clone();
                std::thread::spawn(move || {
                    loop {
                        match read_task_message(&mut stream) {
                            Ok(ref frame @ ah_core::task_manager_wire::TaskManagerMessage::CommandChunk(ref chunk)) => {
                                {
                                    let mut bg = backlog_ref.lock().unwrap();
                                    bg.push(frame.to_length_prefixed_bytes());
                                }
                                if chunk.stream == 0 {
                                    let _ = std::io::stdout().write_all(&chunk.data);
                                    let _ = std::io::stdout().flush();
                                } else {
                                    let _ = std::io::stderr().write_all(&chunk.data);
                                    let _ = std::io::stderr().flush();
                                }
                                let mut followers_guard = followers_ref.lock().unwrap();
                                for f in followers_guard.iter_mut() {
                                    let _ = f.write_all(&frame.to_length_prefixed_bytes());
                                }
                            }
                            Ok(ref frame @ ah_core::task_manager_wire::TaskManagerMessage::PtyData(ref buf)) => {
                                {
                                    let mut bg = backlog_ref.lock().unwrap();
                                    bg.push(frame.to_length_prefixed_bytes());
                                }
                                let _ = std::io::stdout().write_all(buf);
                                let _ = std::io::stdout().flush();
                                let mut followers_guard = followers_ref.lock().unwrap();
                                for f in followers_guard.iter_mut() {
                                    let _ = f.write_all(&frame.to_length_prefixed_bytes());
                                }
                            }
                            Ok(ah_core::task_manager_wire::TaskManagerMessage::ExitStatus(code)) => {
                                let _ = tx_exit.send(SessionEvent::Exited(code as i32));
                                let mut followers_guard = followers_ref.lock().unwrap();
                                for f in followers_guard.iter_mut() {
                                    let _ = f.write_all(
                                        &ah_core::task_manager_wire::TaskManagerMessage::ExitStatus(code)
                                            .to_length_prefixed_bytes(),
                                    );
                                }
                                break;
                            }
                            Ok(other) => {
                                // Forward other frames (resize/signal) to followers for consistency.
                                let framed = other.to_length_prefixed_bytes();
                                {
                                    let mut bg = backlog_ref.lock().unwrap();
                                    bg.push(framed.clone());
                                }
                                let mut followers_guard = followers_ref.lock().unwrap();
                                for f in followers_guard.iter_mut() {
                                    let _ = f.write_all(&framed);
                                }
                            }
                            Err(_) => {
                                // The daemon went away without reporting an
                                // exit status. A follower leaving is not news.
                                if is_daemon {
                                    let _ = tx_exit.send(SessionEvent::DaemonDetached);
                                }
                                break;
                            }
                        }
                    }
                });
            }
        });

        Ok(Self {
            _tmpdir: tmpdir,
            socket_path,
            events_rx: rx,
            handle,
            tx: msg_tx,
            followers: followers_for_return,
            backlog: backlog_for_return,
        })
    }

    /// Wait for the daemon-launched workload to exit and return its status.
    ///
    /// Only the daemon's attaching is bounded (`attach_bound`); once it has
    /// attached, this waits as long as the workload runs, which is the
    /// workload's business, not the launcher's. It fails when the daemon never
    /// attaches or detaches without reporting a status, and never invents a
    /// status: the caller must not mistake a lost workload for a finished one.
    fn wait_exit(&self, attach_bound: std::time::Duration) -> Result<i32> {
        use std::sync::mpsc::RecvTimeoutError;
        match self.events_rx.recv_timeout(attach_bound) {
            Ok(SessionEvent::DaemonAttached) => {}
            Ok(SessionEvent::Exited(code)) => return Ok(code),
            Ok(SessionEvent::DaemonDetached) => {
                anyhow::bail!("the daemon left the session before reporting an exit status")
            }
            Err(RecvTimeoutError::Timeout) => anyhow::bail!(
                "the daemon accepted the launch but did not attach to the session socket \
                 within {attach_bound:?}"
            ),
            Err(RecvTimeoutError::Disconnected) => {
                anyhow::bail!("the session socket's accept loop stopped")
            }
        }
        match self.events_rx.recv() {
            Ok(SessionEvent::Exited(code)) => Ok(code),
            Ok(SessionEvent::DaemonDetached) => {
                anyhow::bail!("the daemon left the session before reporting an exit status")
            }
            Ok(SessionEvent::DaemonAttached) => {
                anyhow::bail!("a second daemon connection on the session socket")
            }
            Err(_) => anyhow::bail!("the session socket's accept loop stopped"),
        }
    }

    fn clone_for_send(&self) -> SessionSender {
        SessionSender {
            tx: self.tx.clone(),
        }
    }
}

#[cfg(target_os = "macos")]
fn read_task_message(
    stream: &mut std::os::unix::net::UnixStream,
) -> std::io::Result<ah_core::task_manager_wire::TaskManagerMessage> {
    use ah_core::task_manager_wire::TaskManagerMessage;
    use std::io::Read;
    let mut len_buf = [0u8; 4];
    stream.read_exact(&mut len_buf)?;
    let len = u32::from_le_bytes(len_buf) as usize;
    let mut buf = vec![0u8; len];
    stream.read_exact(&mut buf)?;
    TaskManagerMessage::from_ssz_bytes(&buf)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, format!("{:?}", e)))
}

/// One `ah sandbox` launch's private temporary directory on macOS
/// (MACSB-AREQ1, `specs/Sandboxing/Local-Sandboxing-on-macOS.md`), with the
/// path a workload inside the launch's chroot sees it at, when it is in one.
#[cfg(target_os = "macos")]
#[derive(Debug)]
struct LaunchTempDir {
    /// The directory, removed when the launch ends.
    dir: ah_core::launch_temp_dir::PrivateLaunchTempDir,
    /// Its path inside the chroot (approach 1), `/tmp/ah-launch-…`; `None`
    /// when the launch has no chroot root.
    inside_chroot: Option<PathBuf>,
}

#[cfg(target_os = "macos")]
impl LaunchTempDir {
    /// The value `TMPDIR`, `TMP` and `TEMP` take for a workload that runs
    /// inside the chroot (`chrooted`) or on the host's own paths.
    fn value_for(&self, chrooted: bool) -> String {
        match (&self.inside_chroot, chrooted) {
            (Some(inside), true) => inside.to_string_lossy().into_owned(),
            _ => self.dir.path().to_string_lossy().into_owned(),
        }
    }

    /// The paths the Seatbelt profile grants for it: the host path (a launch
    /// without a chroot, and the local launcher's fallback), and the path
    /// inside the chroot.
    fn profile_paths(&self) -> Vec<PathBuf> {
        std::iter::once(self.dir.path().to_path_buf())
            .chain(self.inside_chroot.clone())
            .collect()
    }
}

/// Create the launch's private temporary directory (MACSB-AREQ1).
///
/// Without a chroot (approach 2, or approach 1 when no chroot root was
/// prepared) it is in this user's temporary root, as for `ah <agent>`
/// ([`ah_core::launch_temp_dir::PrivateLaunchTempDir::create`]). With one
/// (approach 1), a chrooted workload sees only what the chroot root holds, so
/// it is made in the root's own `tmp/` — a directory of this launch, which no
/// other launch's chroot contains — and the workload is told its path inside
/// the chroot, `/tmp/ah-launch-…`. Either way it is a new `0700` directory
/// owned by this user, which [`LaunchTempDir::dir`] removes.
#[cfg(target_os = "macos")]
fn launch_private_temp_dir(chroot_root: Option<&Path>) -> std::io::Result<LaunchTempDir> {
    use ah_core::launch_temp_dir::PrivateLaunchTempDir;
    let Some(chroot_root) = chroot_root else {
        return Ok(LaunchTempDir {
            dir: PrivateLaunchTempDir::create()?,
            inside_chroot: None,
        });
    };
    let tmp_root = chroot_root.join("tmp");
    std::fs::create_dir_all(&tmp_root)?;
    // `create_in` refuses a `tmp/` this user does not own (or root), so a
    // staging directory someone else prepared under the shared `/tmp` cannot
    // hand the workload a directory they control.
    let dir = PrivateLaunchTempDir::create_in(&tmp_root)?;
    let root = chroot_root.canonicalize()?;
    let inside = dir.path().strip_prefix(&root).map_err(|_| {
        std::io::Error::other(format!(
            "the private temporary directory {} is not inside the chroot root {}",
            dir.path().display(),
            root.display()
        ))
    })?;
    Ok(LaunchTempDir {
        inside_chroot: Some(Path::new("/").join(inside)),
        dir,
    })
}

/// Point this process's `TMPDIR`, `TMP` and `TEMP` at `value`: the launch's
/// private temporary directory (MACSB-AREQ1), as the local launcher hands it
/// to the workload, which inherits this process's environment.
#[cfg(target_os = "macos")]
fn set_temp_dir_env(value: &str) {
    for key in ah_core::launch_temp_dir::TEMP_DIR_ENV_VARS {
        std::env::set_var(key, value);
    }
}

/// Whether the privileged daemon applies the chroot a launch request names:
/// never under approach 2, and not when `AH_MACOS_DISABLE_CHROOT` turns it
/// off for debugging. [`build_macos_launch_request`] sends this decision to
/// the daemon, and the launch tells its workload the temporary directory's
/// path in the view the daemon will give it.
#[cfg(target_os = "macos")]
fn macos_daemon_applies_chroot() -> bool {
    let approach_2 = std::env::var("AH_MACOS_SANDBOX_APPROACH").map_or(true, |v| v == "2");
    !approach_2
        && std::env::var("AH_MACOS_DISABLE_CHROOT")
            .map(|v| v != "1" && v.to_lowercase() != "true")
            .unwrap_or(true)
}

#[cfg(any(test, target_os = "macos"))]
fn default_macos_chroot_staging_dir() -> PathBuf {
    PathBuf::from("/tmp").join("ah-sandbox-chroot")
}

#[cfg(target_os = "macos")]
fn build_macos_launch_request(
    command: &[String],
    env_vars: &[(String, String)],
    workdir: Option<&Path>,
    chroot_root: Option<&Path>,
    launcher_config: &ah_macos_launcher::LauncherConfig,
    session_socket: Option<&Path>,
) -> Result<MacosLaunchRequest> {
    use std::os::unix::ffi::OsStrExt;

    // Pass through all environment variables from the caller. This ensures user-defined
    // env vars (API keys, custom configs, etc.) are available in the sandboxed process.
    // We only filter out a small denylist of variables that could cause issues or leak
    // sensitive host information that should not be visible in the sandbox.
    fn filter_env(env: &[(String, String)]) -> Vec<(String, String)> {
        const DENIED_KEYS: &[&str] = &[
            // These are set by the sandbox infrastructure and should not be inherited
            "OLDPWD",
            // Potentially sensitive host-specific variables
            "SSH_AUTH_SOCK",
            "SSH_AGENT_PID",
            "GPG_AGENT_INFO",
        ];

        env.iter()
            .filter(|(k, _)| !DENIED_KEYS.contains(&k.as_str()))
            .cloned()
            .collect()
    }

    let filtered_env = filter_env(env_vars);

    let argv: Vec<Vec<u8>> = command.iter().map(|s| s.as_bytes().to_vec()).collect();
    let env: Vec<(Vec<u8>, Vec<u8>)> = filtered_env
        .iter()
        .map(|(k, v)| (k.as_bytes().to_vec(), v.as_bytes().to_vec()))
        .collect();

    let allow_read = launcher_config.allow_read.iter().map(|s| s.as_bytes().to_vec()).collect();
    let allow_write = launcher_config.allow_write.iter().map(|s| s.as_bytes().to_vec()).collect();
    let allow_exec = launcher_config.allow_exec.iter().map(|s| s.as_bytes().to_vec()).collect();
    let deny_read = launcher_config.deny_read.iter().map(|s| s.as_bytes().to_vec()).collect();
    let allow_unix_sockets = launcher_config
        .allow_unix_sockets
        .iter()
        .map(|s| s.as_bytes().to_vec())
        .collect();
    let mmap_exec_allowlist = launcher_config
        .mmap_exec_allowlist
        .iter()
        .map(|s| s.as_bytes().to_vec())
        .collect();
    let mmap_exec_policy = match launcher_config.mmap_exec_policy {
        ah_macos_launcher::MmapExecPolicy::Allow => 0,
        ah_macos_launcher::MmapExecPolicy::DenyWithAllowlist => 1,
        ah_macos_launcher::MmapExecPolicy::Deny => 2,
    };

    let workdir_bytes = workdir
        .unwrap_or_else(|| std::path::Path::new("/"))
        .as_os_str()
        .as_bytes()
        .to_vec();
    let chroot_bytes = chroot_root.map(|p| p.as_os_str().as_bytes().to_vec()).unwrap_or_default();
    let use_pty_mode = session_socket.is_some();
    let session_socket: Vec<u8> =
        session_socket.map(|p| p.as_os_str().as_bytes().to_vec()).unwrap_or_default();

    // Testing escape hatches: allow disabling seatbelt and chroot via env to
    // isolate PTY/data-plane issues without sandbox policy noise.
    let apply_seatbelt = std::env::var("AH_MACOS_DISABLE_SEATBELT")
        .map(|v| v != "1" && v.to_lowercase() != "true")
        .unwrap_or(true);

    // Approach 2 (Seatbelt without chroot) disables chroot entirely.
    // Also honor AH_MACOS_DISABLE_CHROOT for debugging.
    let apply_chroot = macos_daemon_applies_chroot();

    // stdio_mode controls how the daemon handles the child process's I/O:
    // - 1: CLI sends 3 stdio FDs (stdin/stdout/stderr) via SCM_RIGHTS
    // - 2: Daemon creates PTY pair locally
    // - 3: CLI creates PTY pair and sends slave FD via SCM_RIGHTS (preferred)
    //
    // Mode 3 is preferred for interactive sessions because the CLI owns the
    // PTY master and can properly handle raw mode, echo control, and resize.
    let (stdio_mode, fd_count) = if use_pty_mode { (3u8, 1u8) } else { (1u8, 3u8) };

    Ok(MacosLaunchRequest {
        argv,
        env,
        workdir: workdir_bytes,
        chroot: chroot_bytes,
        uid: unsafe { libc::geteuid() },
        gid: unsafe { libc::getegid() },
        allow_read,
        allow_write,
        allow_exec,
        deny_read,
        allow_unix_sockets,
        allow_network: launcher_config.allow_network,
        allow_file_map: launcher_config.allow_file_map,
        mmap_exec_policy,
        mmap_exec_allowlist,
        harden_process: launcher_config.harden_process,
        apply_seatbelt,
        session_socket,
        stdio_mode,
        fd_count,
        apply_chroot,
    })
}

/// Recorder configuration for the macOS sandbox daemon's external-PTY relay.
///
/// External-PTY mode (the LR3 dev-vm path where the *daemon* owns the agent
/// process): the SC17 MITM-proxy + trace-shim env injection is intentionally
/// NOT applied here because the recorder doesn't own the agent's environment
/// in this mode — it relays bytes through an externally-managed PTY. Those
/// injection points sit in the spawning path
/// (`InVmLocalServices::execute_agent`).
///
/// Deliberately gated `any(test, target_os = "macos")` rather than
/// `target_os = "macos"`, following `default_macos_chroot_staging_dir` above.
/// Apart from the struct's own `Default` impl in `ah-recorder`, this is the
/// only `PassthroughRecorderConfig` literal in the workspace that names every
/// field instead of ending in `..Default::default()`, so while it
/// lived inside the macOS-only caller, adding a field to the struct compiled
/// fine on Linux and Windows and broke the `aarch64-darwin` build alone —
/// which is exactly how `require_confirmed_retirement` got in. Keeping the
/// literal on the `test` cfg means `cargo clippy --all-targets` on any host
/// now reports the missing field, and
/// `external_pty_relay_config_is_a_relay_not_an_owner` pins every one of the
/// field values, so a value drift fails on every host too.
#[cfg(any(test, target_os = "macos"))]
fn external_pty_relay_recorder_config(
    session_socket_path: &Path,
    cols: u16,
    rows: u16,
    output_buffer: &std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
) -> ah_recorder::passthrough_recorder::PassthroughRecorderConfig {
    ah_recorder::passthrough_recorder::PassthroughRecorderConfig {
        before_teardown: None,
        command: String::new(), // Not used for external PTY mode
        args: Vec::new(),
        env_vars: Vec::new(),
        env_remove: Vec::new(),
        // External-PTY mode spawns no child, so there is no launch to apply
        // the non-interactive defaults to: the snapshots daemon created the
        // agent process and owns its environment.
        non_interactive: false,
        // External-PTY mode does not spawn a child, so there is no cwd to
        // set; the externally-managed PTY owns the agent process.
        cwd: None,
        session_socket_path: Some(session_socket_path.to_path_buf()),
        pty_cols: cols,
        pty_rows: rows,
        out_file: None, // Don't record to .ahr file
        append_recording: false,
        brotli_q: 4,
        session_socket_max_frames: 1024,
        session_socket_max_bytes: 4 * 1024 * 1024, // 4 MiB
        follower_send_timeout_ms: 500,
        session_socket_grace_period_ms: 5000, // 5 seconds
        output_buffer: Some(output_buffer.clone()),
        output_buffer_max_bytes: None,
        mitm_proxy_listen: None,
        mitm_proxy_env: None,
        trace_shim_path: None,
        // External-PTY mode never spawns the agent — it relays bytes
        // through a PTY whose child was created elsewhere — so there is
        // no identity to impersonate and the caller's own token stands.
        spawn_identity: ah_core::session_identity::SpawnIdentity::InheritCallerToken,
        // External-PTY mode does no executor-side file-link resolution
        // (like the MITM/trace-shim injection above, it doesn't own the
        // agent's environment here), so no link-resolver root.
        link_resolver_root: None,
        // A relay records nothing, so it has no session spans to export.
        telemetry: None,
        // A relay serves no agent upgrade: it has no runner to fence.
        input_gate: None,
        handover: None,
        // A relay spawns no agent, so there is no session cgroup to join.
        session_cgroup_join: None,
        // Best-effort finalization, the value every other production
        // construction site takes via `Default`; the one exception is ACP
        // `terminal/create` in `ah-agents`, which spawns and owns its command
        // and sets it to `true` so `terminal/release` can prove that command
        // was retired. `require_confirmed_retirement`
        // means "require owned process-tree and capture-task retirement";
        // this recorder owns no process tree — the snapshots daemon spawned
        // the agent and holds the slave FD — and
        // `PassthroughRecorder::run_external_pty` never calls
        // `retire_capture()`, returning `RecordingRetirement::NotRequested`
        // unconditionally. Setting it would only switch `run()` onto the
        // owned-retirement teardown — the session-socket grace period set
        // above is skipped once a shutdown has been requested (`self.running`
        // cleared) and cut short by a shutdown notification, though an
        // ordinary exit still waits it out, and the socket is drained with
        // `shutdown_and_wait()` — machinery that exists to confirm a
        // retirement this relay can never report.
        require_confirmed_retirement: false,
    }
}

/// What became of a launch the privileged daemon was asked to run (approach
/// 1 of `ah sandbox`, `specs/Sandboxing/Local-Sandboxing-on-macOS.md` §15).
///
/// The three cases are distinct because only one of them permits running the
/// command with the local launcher instead: a command must never run twice.
#[cfg(target_os = "macos")]
#[derive(Debug)]
enum DaemonLaunchOutcome {
    /// The daemon provably started nothing: it was unreachable or refused the
    /// launch. The local launcher may run the command.
    NotStarted(anyhow::Error),
    /// The daemon ran the workload, which exited with this status.
    Exited(i32),
    /// The daemon may have started the workload, but its exit status could
    /// not be learned. The command must not be run again.
    Lost(anyhow::Error),
}

/// How long the daemon has to answer a launch request. The daemon answers
/// once it has spawned the workload (or refused to), so this bounds the
/// acceptance alone — never the workload's run, which may take as long as
/// it takes. A daemon that misses it may still be starting the workload, so
/// its silence is a [`DaemonLaunchOutcome::Lost`], not a fallback.
#[cfg(target_os = "macos")]
const DAEMON_LAUNCH_ACCEPT_BOUND: std::time::Duration = std::time::Duration::from_secs(5);

/// Run approach 1's launch: hand the command to the privileged daemon, and
/// run it with `local_launch` only when the daemon started nothing.
///
/// `daemon_launch` blocks until the daemon-run workload has exited (it runs
/// on the blocking pool, unbounded: the workload's duration is not this
/// launcher's to cut short). Its exit status becomes the result: `Ok` for
/// zero, otherwise a [`SandboxCommandFailed`] carrying the status, the same
/// way the local launcher reports a failed command.
#[cfg(target_os = "macos")]
async fn run_daemon_launch_or_fall_back<D, L, Fut>(daemon_launch: D, local_launch: L) -> Result<()>
where
    D: FnOnce() -> DaemonLaunchOutcome + Send + 'static,
    L: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<()>>,
{
    let outcome = tokio::task::spawn_blocking(daemon_launch).await.unwrap_or_else(|join_error| {
        DaemonLaunchOutcome::Lost(
            anyhow::Error::new(join_error).context("the daemon launch thread failed"),
        )
    });
    match outcome {
        DaemonLaunchOutcome::Exited(0) => Ok(()),
        // The daemon reports the status as a shell would
        // (`session_exit_code`: the code, or `128 + N` for signal `N`).
        DaemonLaunchOutcome::Exited(code) => {
            Err(SandboxCommandFailed::from_daemon_code(code).into())
        }
        DaemonLaunchOutcome::NotStarted(error) => {
            tracing::warn!(
                error = %ErrorChain(&error),
                "Daemon launch unavailable; falling back to local launcher"
            );
            local_launch().await
        }
        DaemonLaunchOutcome::Lost(error) => Err(error.context(
            "daemon launch failed after the request was sent; not running the command \
             locally, because the daemon may be running it",
        )),
    }
}

/// Ask the privileged daemon (`client`) to run `request`, relay the
/// workload's terminal I/O, and wait for its exit status on `session_server`.
#[cfg(target_os = "macos")]
fn launch_via_daemon(
    client: &DaemonClient,
    request: MacosLaunchRequest,
    session_server: SessionServer,
) -> DaemonLaunchOutcome {
    use std::io::Read;
    use std::io::Write;
    use std::os::unix::io::AsRawFd;

    match std::env::var("AH_FS_SNAPSHOTS_DAEMON_SOCKET") {
        Ok(path) => {
            tracing::info!(target: "ah_cli::sandbox", socket = %path, "Using macOS snapshots daemon socket")
        }
        Err(_) => {
            tracing::info!(target: "ah_cli::sandbox", "Using default macOS snapshots daemon socket")
        }
    }

    // Forward terminal signals and resizes to the daemon so the child sees
    // Ctrl+C/Ctrl+\\ and window size changes just like a local process. The
    // guards end the forwarding when this function returns, on every path:
    // after the workload's exit status, and before a launch the daemon
    // refused falls back to the local launcher, whose stand-in installs its
    // own forwarding for its own child.
    let _signal_forwarding = spawn_signal_forwarder(session_server.clone_for_send());
    let _resize_forwarding = spawn_resize_forwarder(session_server.clone_for_send());

    let stdio_mode = request.stdio_mode;

    // For PTY mode (stdio_mode == 3), we create the PTY pair and set up I/O relay.
    // The slave FD is sent to the daemon, and we keep the master for local I/O.
    let pty_pair_opt: Option<ah_recorder::PtyPair> = if stdio_mode == 3 {
        use ah_recorder::pty_utils::create_pty_pair;

        // Get terminal size for the PTY
        let (cols, rows) = ah_recorder::usable_terminal_dimensions(crossterm::terminal::size())
            .unwrap_or((80, 24));

        match create_pty_pair(cols, rows) {
            Ok(pty_pair) => {
                tracing::debug!(
                    target: "ah_cli::sandbox",
                    cols,
                    rows,
                    "Created PTY pair for daemon launch (stdio_mode=3)"
                );
                Some(pty_pair)
            }
            Err(err) => {
                tracing::warn!(
                    target: "ah_cli::sandbox",
                    error = %ErrorChain(&err),
                    "Failed to create PTY pair; falling back to stdin forwarding"
                );
                None
            }
        }
    } else {
        None
    };

    // Set up I/O forwarding based on whether we have a PTY pair
    // For PTY mode (stdio_mode == 3), we use PassthroughRecorder to handle:
    // - Session socket creation for multi-follower support
    // - Live output streaming to CLI terminal via self-follower
    // - Backlog preservation for late-joining followers
    // - Bidirectional communication (input injection, signals, resize)
    //
    // The value is the recorder and follower threads, and the recorder's
    // session socket, which the stdin forwarder connects to once the daemon
    // has accepted the launch.
    #[allow(clippy::type_complexity)]
    let relay_handles: Option<(
        std::thread::JoinHandle<()>,
        std::thread::JoinHandle<()>,
        PathBuf,
    )> = if let Some(ref pty_pair) = pty_pair_opt {
        use ah_recorder::passthrough_recorder::PassthroughRecorder;
        use ah_recorder::pty_utils::PtyMasterHandle;
        use std::os::unix::io::{AsRawFd, FromRawFd};
        use std::sync::Arc;
        use std::sync::Mutex;

        // Create session socket path in temp directory
        let session_socket_path =
            std::env::temp_dir().join(format!("ah-sandbox-session-{}.sock", std::process::id()));

        tracing::info!(
            target: "ah_cli::sandbox",
            session_socket = %session_socket_path.display(),
            "Creating session socket for multi-follower support"
        );

        // Get terminal size for the PTY
        let (cols, rows) = ah_recorder::usable_terminal_dimensions(crossterm::terminal::size())
            .unwrap_or((80, 24));

        // Create PtyMasterHandle from the PTY pair's master FD
        // We need to duplicate the FD because PtyMasterHandle takes ownership
        let master_fd = pty_pair.master.as_raw_fd();
        let dup_fd = unsafe { libc::dup(master_fd) };
        if dup_fd < 0 {
            panic!("failed to dup PTY master for PassthroughRecorder");
        }

        let pty_master_handle =
            PtyMasterHandle::from_owned_fd(unsafe { std::os::fd::OwnedFd::from_raw_fd(dup_fd) })
                .expect("failed to create PtyMasterHandle");

        // Create output buffer for capturing output
        let output_buffer = Arc::new(Mutex::new(Vec::new()));

        // Configure PassthroughRecorder with session socket. Built by the
        // helper above, which every host's test build also compiles, so that
        // a new `PassthroughRecorderConfig` field is a compile error on every
        // host rather than only on `aarch64-darwin`.
        let config =
            external_pty_relay_recorder_config(&session_socket_path, cols, rows, &output_buffer);

        // Spawn recorder in a separate thread with its own Tokio runtime
        let recorder_handle = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("failed to create Tokio runtime");

            rt.block_on(async move {
                match PassthroughRecorder::from_pty_master(pty_master_handle, config).await {
                    Ok(mut recorder) => {
                        tracing::info!(
                            target: "ah_cli::sandbox",
                            "PassthroughRecorder started successfully"
                        );
                        match recorder.run().await {
                            Ok(result) => {
                                tracing::info!(
                                    target: "ah_cli::sandbox",
                                    exit_code = ?result.exit_status.code,
                                    output_bytes = result.stats.total_output_bytes,
                                    "PassthroughRecorder completed"
                                );
                            }
                            Err(e) => {
                                tracing::error!(
                                    target: "ah_cli::sandbox",
                                    error = %ErrorChain(&e),
                                    "PassthroughRecorder run error"
                                );
                            }
                        }
                    }
                    Err(e) => {
                        tracing::error!(
                            target: "ah_cli::sandbox",
                            error = %ErrorChain(&e),
                            "Failed to create PassthroughRecorder"
                        );
                    }
                }
            })
        });

        // The stdin forwarder starts only once the daemon has accepted the
        // launch (`spawn_pty_stdin_forwarder`, below): started earlier, it
        // would sit in a `read` of this process's standard input while the
        // local launcher runs the command instead, and steal its input.
        let stdin_socket_path = session_socket_path.clone();

        // Spawn follower thread to relay output to stdout
        // This connects to our own session socket to display output in real-time
        let follower_handle = std::thread::spawn(move || {
            use std::io::{Read, Write};
            use std::os::unix::net::UnixStream;

            // Wait for session socket to be created
            let socket_ready = std::time::Instant::now();
            while !session_socket_path.exists() {
                if socket_ready.elapsed() > std::time::Duration::from_secs(5) {
                    tracing::error!(
                        target: "ah_cli::sandbox",
                        "Session socket not created after 5 seconds"
                    );
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }

            // Connect to session socket
            match UnixStream::connect(&session_socket_path) {
                Ok(mut stream) => {
                    tracing::debug!(
                        target: "ah_cli::sandbox",
                        "Connected to session socket as follower"
                    );

                    // Read TaskManagerMessage frames from session socket
                    let mut stdout = std::io::stdout();
                    loop {
                        // Read length prefix (4 bytes, little-endian)
                        let mut len_buf = [0u8; 4];
                        match stream.read_exact(&mut len_buf) {
                            Ok(()) => {}
                            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
                            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                            Err(_) => break,
                        }

                        let len = u32::from_le_bytes(len_buf) as usize;
                        if len == 0 || len > 16 * 1024 * 1024 {
                            // Sanity check: reject empty or too-large frames
                            tracing::warn!(
                                target: "ah_cli::sandbox",
                                len = len,
                                "Invalid message length, closing follower"
                            );
                            break;
                        }

                        // Read message payload
                        let mut msg_buf = vec![0u8; len];
                        match stream.read_exact(&mut msg_buf) {
                            Ok(()) => {}
                            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
                            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                            Err(_) => break,
                        }

                        // Decode TaskManagerMessage
                        use ssz::Decode;
                        match ah_core::task_manager_wire::TaskManagerMessage::from_ssz_bytes(
                            &msg_buf,
                        ) {
                            Ok(msg) => {
                                match msg {
                                    ah_core::task_manager_wire::TaskManagerMessage::PtyData(
                                        data,
                                    ) => {
                                        // Write PTY output to stdout
                                        if stdout.write_all(&data).is_err() {
                                            break;
                                        }
                                        let _ = stdout.flush();
                                    }
                                    ah_core::task_manager_wire::TaskManagerMessage::PtyExit(
                                        code,
                                    ) => {
                                        // Command exited, close follower
                                        tracing::debug!(
                                            target: "ah_cli::sandbox",
                                            exit_code = code,
                                            "Received PtyExit, closing follower"
                                        );
                                        break;
                                    }
                                    ah_core::task_manager_wire::TaskManagerMessage::PtyResize(
                                        (cols, rows),
                                    ) => {
                                        // Ignore resize events (we're just observing)
                                        tracing::trace!(
                                            target: "ah_cli::sandbox",
                                            cols = cols,
                                            rows = rows,
                                            "Received PtyResize"
                                        );
                                    }
                                    _ => {
                                        // Ignore other message types
                                        tracing::trace!(
                                            target: "ah_cli::sandbox",
                                            "Received non-PTY message: {:?}",
                                            msg
                                        );
                                    }
                                }
                            }
                            Err(e) => {
                                // Deliberately `?` (Debug), not [`ErrorChain`]:
                                // `ssz::DecodeError` is a leaf enum with no
                                // `source()` and no `Display`, so its Debug —
                                // which names the variant and its byte
                                // lengths — is the complete diagnostic. There
                                // is no cause chain here to lose.
                                tracing::warn!(
                                    target: "ah_cli::sandbox",
                                    error = ?e,
                                    "Failed to decode TaskManagerMessage"
                                );
                                break;
                            }
                        }
                    }

                    tracing::debug!(
                        target: "ah_cli::sandbox",
                        "Follower connection closed"
                    );
                }
                Err(e) => {
                    tracing::error!(
                        target: "ah_cli::sandbox",
                        error = %ErrorChain(&e),
                        "Failed to connect to session socket"
                    );
                }
            }

            // Clean up session socket
            let _ = std::fs::remove_file(&session_socket_path);
        });

        Some((recorder_handle, follower_handle, stdin_socket_path))
    } else {
        None
    };

    // The launch request is answered as soon as the daemon has spawned the
    // workload (or has refused to); the workload's exit status arrives later,
    // over the session socket. Only this exchange is what a failure may fall
    // back from, and only when the daemon provably started nothing.
    let accepted = if let Some(ref pty_pair) = pty_pair_opt {
        // stdio_mode == 3: Send the slave FD to the daemon
        let slave_fd = pty_pair.slave.as_raw_fd();
        client.launch_agentharborfs_sandbox_with_fds(request, &[slave_fd])
    } else if stdio_mode == 1 {
        let fds: [std::os::unix::io::RawFd; 3] = [
            unsafe { libc::dup(std::io::stdin().as_raw_fd()) },
            unsafe { libc::dup(std::io::stdout().as_raw_fd()) },
            unsafe { libc::dup(std::io::stderr().as_raw_fd()) },
        ];
        let accepted = client.launch_agentharborfs_sandbox_with_fds(request, &fds);
        // `SCM_RIGHTS` gave the daemon its own copies; ours were only the
        // vehicle.
        for fd in fds {
            if fd >= 0 {
                // SAFETY: each descriptor is a `dup` this function owns.
                unsafe { libc::close(fd) };
            }
        }
        accepted
    } else {
        // stdio_mode == 2: Daemon creates PTY locally
        client.launch_agentharborfs_sandbox(request)
    };

    // Our copy of the PTY slave must close whether or not the daemon took
    // the launch: the daemon holds its own (received over `SCM_RIGHTS`), and
    // the recorder sees the master's end-of-file only once every copy of the
    // slave is closed — the workload's exit, or at once when nothing started.
    let output_relayed_through_pty = pty_pair_opt.is_some();
    drop(pty_pair_opt);

    let result = match accepted {
        Ok(result) => result,
        Err(error) => return daemon_launch_error_outcome(error),
    };

    // The workload exists now, so this process's standard input is its
    // input. The forwarder is never joined: it blocks reading the terminal,
    // which may never end, and dies with this process.
    match &relay_handles {
        Some((_, _, recorder_socket)) => spawn_pty_stdin_forwarder(recorder_socket.clone()),
        None => {
            // Non-PTY mode: forward stdin via TaskManagerMessage
            let input_session = session_server.clone_for_send();
            std::thread::spawn(move || {
                let mut stdin = std::io::stdin();
                let mut buf = [0u8; 4096];
                while let Ok(n) = stdin.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    input_session.send(
                        ah_core::task_manager_wire::TaskManagerMessage::InjectInput(
                            buf[..n].to_vec(),
                        ),
                    );
                }
            });
        }
    }

    // For PTY mode, stdout/stderr are relayed through the PTY master, not via result.
    // For other modes, write the captured output.
    if !output_relayed_through_pty {
        let _ = std::io::stdout().write_all(&result.stdout);
        let _ = std::io::stderr().write_all(&result.stderr);
    }

    // From here on the workload exists, so nothing below may report it as
    // not started: a failure to learn its status is `Lost`, never a reason
    // to run the command a second time.
    let outcome = match session_server.wait_exit(DAEMON_SESSION_ATTACH_BOUND) {
        Ok(code) => DaemonLaunchOutcome::Exited(code),
        Err(error) => DaemonLaunchOutcome::Lost(
            error.context("the daemon started the command but its exit status was lost"),
        ),
    };

    // Let the output relay drain what the workload wrote before it exited.
    // The recorder ends at the PTY master's end-of-file, which a process the
    // workload left behind holding the slave can postpone indefinitely, so
    // it alone is bounded. Once it has ended, the follower has a finite
    // backlog and ends after writing it, however slowly this process's
    // standard output is consumed (`| less`), so it is waited for in full:
    // bounding it would cut off output the workload did produce.
    if let Some((recorder_handle, follower_handle, _)) = relay_handles {
        if join_within(recorder_handle, DAEMON_RELAY_DRAIN_BOUND) {
            let _ = follower_handle.join();
        } else {
            tracing::warn!(
                target: "ah_cli::sandbox",
                bound = ?DAEMON_RELAY_DRAIN_BOUND,
                "the PTY stayed open after the workload exited; not waiting for its output relay"
            );
        }
    }

    outcome
}

/// Forward this process's standard input to the PTY recorder's session
/// socket at `recorder_socket`, as `InjectInput` frames, on a detached thread
/// (approach 1 of `ah sandbox`, PTY mode).
#[cfg(target_os = "macos")]
fn spawn_pty_stdin_forwarder(recorder_socket: PathBuf) {
    std::thread::spawn(move || {
        use std::io::Read;
        use std::os::unix::net::UnixStream;

        // Wait for session socket to be created
        let socket_ready = std::time::Instant::now();
        while !recorder_socket.exists() {
            if socket_ready.elapsed() > std::time::Duration::from_secs(5) {
                tracing::error!(
                    target: "ah_cli::sandbox",
                    "Session socket not created for stdin forwarding"
                );
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }

        // Connect to session socket for sending input
        match UnixStream::connect(&recorder_socket) {
            Ok(mut stream) => {
                tracing::debug!(
                    target: "ah_cli::sandbox",
                    "Connected to session socket for stdin forwarding"
                );

                let mut stdin = std::io::stdin();
                let mut buf = [0u8; 4096];
                loop {
                    match stdin.read(&mut buf) {
                        Ok(0) => break, // EOF
                        Ok(n) => {
                            // Create InjectInput message
                            let msg = ah_core::task_manager_wire::TaskManagerMessage::InjectInput(
                                buf[..n].to_vec(),
                            );
                            let framed = msg.to_length_prefixed_bytes();

                            // Send to session socket
                            use std::io::Write;
                            if stream.write_all(&framed).is_err() {
                                break;
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                }

                tracing::debug!(
                    target: "ah_cli::sandbox",
                    "Stdin forwarding closed"
                );
            }
            Err(e) => {
                tracing::error!(
                    target: "ah_cli::sandbox",
                    error = %ErrorChain(&e),
                    "Failed to connect to session socket for stdin"
                );
            }
        }
    });
}

/// How long the PTY recorder has, after the workload's exit status arrived,
/// to read the output still buffered in the PTY and reach the master's
/// end-of-file. Only a process the workload left holding the PTY slave keeps
/// it from doing so.
#[cfg(target_os = "macos")]
const DAEMON_RELAY_DRAIN_BOUND: std::time::Duration = std::time::Duration::from_secs(2);

/// Join `handle` if it finishes within `bound`; otherwise leave it detached.
/// Returns whether it finished.
#[cfg(target_os = "macos")]
fn join_within(handle: std::thread::JoinHandle<()>, bound: std::time::Duration) -> bool {
    let deadline = std::time::Instant::now() + bound;
    while !handle.is_finished() {
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let _ = handle.join();
    true
}

/// Classify a failed launch request by whether the daemon can have started
/// the workload.
///
/// The daemon answers a launch request only after it has spawned the
/// workload or decided not to (`Response::Error` is returned only before or
/// instead of a successful spawn), so:
///
/// - **not started** — the socket could not be reached (`ConnectionError`:
///   nothing was sent), the daemon answered with a refusal (`DaemonError`),
///   or the request was refused before sending (`RefusedUnderTest`). The
///   local launcher may run the command instead.
/// - **lost** — the request went out but no well-formed answer came back
///   (`CommunicationError`, which includes the acceptance bound expiring,
///   and `ProtocolError`). The daemon may already be running the workload,
///   so running it locally could run it twice.
#[cfg(target_os = "macos")]
fn daemon_launch_error_outcome(
    error: ah_fs_snapshots_daemon::client::DaemonError,
) -> DaemonLaunchOutcome {
    use ah_fs_snapshots_daemon::client::DaemonError;
    match error {
        DaemonError::ConnectionError(_)
        | DaemonError::DaemonError(_)
        | DaemonError::RefusedUnderTest(_) => DaemonLaunchOutcome::NotStarted(
            anyhow::Error::new(error).context("the daemon did not start the command"),
        ),
        DaemonError::CommunicationError(_) | DaemonError::ProtocolError(_) => {
            DaemonLaunchOutcome::Lost(anyhow::Error::new(error).context(
                "the daemon did not answer the launch request; it may have started the command",
            ))
        }
    }
}

/// Prefer the sandbox-tools binary for SIP-protected commands so DYLD shim injection works.
#[cfg(target_os = "macos")]
fn rewrite_command_with_sandbox_tools(
    mut command: Vec<String>,
    tools_dir: Option<&Path>,
    original_path: &str,
) -> Vec<String> {
    let tools_dir = match tools_dir {
        Some(dir) => dir,
        None => return command,
    };

    if command.is_empty() {
        return command;
    }

    let resolved = resolve_command_path(&command[0], original_path);
    let is_sip_tool = resolved
        .as_ref()
        .map(|p| p.starts_with("/bin") || p.starts_with("/usr/bin"))
        .unwrap_or(false);

    if is_sip_tool {
        if let Some(name) = resolved
            .as_ref()
            .and_then(|p| p.file_name())
            .or_else(|| Path::new(&command[0]).file_name())
        {
            let candidate = tools_dir.join("bin").join(name);
            if is_executable_file(&candidate) {
                command[0] = candidate.to_string_lossy().into_owned();
            }
        }
    }

    command
}

/// Rewrite command paths for use inside a chroot environment.
/// Transforms sandbox-tools paths from /nix/store/.../sandbox-tools/bin/<binary> to /bin/<binary>
/// since the chroot contains a copy of the binaries at /bin.
#[cfg(target_os = "macos")]
fn rewrite_command_for_chroot(mut command: Vec<String>, tools_dir: Option<&Path>) -> Vec<String> {
    if command.is_empty() {
        return command;
    }

    let tools_bin = tools_dir.map(|d| d.join("bin"));

    // Check if argv[0] is inside the sandbox-tools bin directory
    let cmd_path = Path::new(&command[0]);
    if let Some(ref tools_bin_path) = tools_bin {
        if cmd_path.starts_with(tools_bin_path) {
            // Extract just the binary name and prepend /bin/
            if let Some(binary_name) = cmd_path.file_name() {
                let chroot_path = Path::new("/bin").join(binary_name);
                tracing::debug!(
                    original = %command[0],
                    chroot_path = %chroot_path.display(),
                    "Rewrote command path for chroot"
                );
                command[0] = chroot_path.to_string_lossy().into_owned();
            }
        }
    }

    command
}

#[cfg(target_os = "macos")]
fn mirror_absolute_path(chroot_root: &Path, abs_target: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::symlink;

    // abs_target like /Users/…/workspace
    let mut cursor = PathBuf::from(chroot_root);
    // skip root component
    for comp in abs_target.components() {
        match comp {
            std::path::Component::RootDir => continue,
            std::path::Component::Normal(c) => {
                cursor.push(c);
            }
            _ => continue,
        }
    }

    if let Some(parent) = cursor.parent() {
        std::fs::create_dir_all(parent)?;
    }

    if cursor.exists() {
        return Ok(());
    }

    // create a symlink at the absolute path inside chroot pointing to "/" (chroot root)
    symlink("/", &cursor)
}

/// Copy the contents of a directory into the chroot, following symlinks and copying actual files.
/// This is necessary because symlinks pointing to absolute paths outside the chroot cannot be
/// resolved after chroot() is called.
///
/// The function recursively copies all files and directories, dereferencing symlinks so that
/// actual file contents are copied rather than symbolic link targets that would become invalid
/// after chroot.
#[cfg(target_os = "macos")]
fn copy_dir_to_chroot(src: &Path, dst: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    if !dst.exists() {
        std::fs::create_dir_all(dst)?;
    }

    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());

        // Canonicalize to follow symlinks and get the real path
        let real_src = match src_path.canonicalize() {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!(
                    path = %src_path.display(),
                    error = %ErrorChain(&e),
                    "Failed to canonicalize path, skipping"
                );
                continue;
            }
        };

        let metadata = match std::fs::metadata(&real_src) {
            Ok(m) => m,
            Err(e) => {
                tracing::warn!(
                    path = %real_src.display(),
                    error = %ErrorChain(&e),
                    "Failed to read metadata, skipping"
                );
                continue;
            }
        };

        if metadata.is_dir() {
            // Recursively copy subdirectories
            copy_dir_to_chroot(&real_src, &dst_path)?;
        } else if metadata.is_file() {
            // Copy file contents
            std::fs::copy(&real_src, &dst_path)?;
            // Preserve executable permission if present
            let perms = metadata.permissions();
            if perms.mode() & 0o111 != 0 {
                // Source is executable, make destination executable too
                let mut dst_perms = std::fs::metadata(&dst_path)?.permissions();
                dst_perms.set_mode(dst_perms.mode() | 0o111);
                std::fs::set_permissions(&dst_path, dst_perms)?;
            }
        }
        // Skip other file types (sockets, devices, etc.)
    }

    Ok(())
}

/// Platform-specific `(prefix, suffix)` for a shim cdylib built from the
/// Cargo crate named `crate_stem` (with `-` already replaced by `_`).
///
/// Cargo names a `cdylib` `libfoo.so` / `libfoo.dylib` on Unix but plain
/// `foo.dll` on Windows, so both spellings are derived here rather than
/// hard-coded per shim.
fn shim_library_parts(crate_stem: &str) -> (String, &'static str) {
    #[cfg(target_os = "linux")]
    let (prefix, suffix) = (format!("lib{crate_stem}"), ".so");
    #[cfg(target_os = "macos")]
    let (prefix, suffix) = (format!("lib{crate_stem}"), ".dylib");
    #[cfg(target_os = "windows")]
    let (prefix, suffix) = (crate_stem.to_string(), ".dll");
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    let (prefix, suffix) = (format!("lib{crate_stem}"), ".so");

    (prefix, suffix)
}

/// Search a single directory for the shim cdylib built from `crate_stem`.
fn find_shim_library_in_dir(dir: &std::path::Path, crate_stem: &str) -> Option<std::path::PathBuf> {
    let (prefix, suffix) = shim_library_parts(crate_stem);

    let direct = dir.join(format!("{prefix}{suffix}"));
    if direct.is_file() {
        return Some(direct);
    }

    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if let Some(name) = path.file_name().and_then(std::ffi::OsStr::to_str) {
                if name.starts_with(prefix.as_str()) && name.ends_with(suffix) && path.is_file() {
                    return Some(path);
                }
            }
        }
    }

    None
}

/// Locate an interpose shim cdylib produced by the workspace build.
///
/// `crate_stem` is the Cargo crate name with `-` replaced by `_` (e.g.
/// `agentharborfs_interpose_shim`). `env_override` names an environment variable
/// holding an explicit path, which wins over every search location.
///
/// The search order below is shared by every shim so that a packaged
/// install, a Nix devshell, and an in-tree `cargo build` all resolve the
/// same way.
fn find_shim_library(crate_stem: &str, env_override: &str) -> Option<std::path::PathBuf> {
    use std::path::PathBuf;

    if let Some(path) = std::env::var_os(env_override).map(PathBuf::from) {
        if path.is_file() {
            return Some(path);
        }
    }

    if let Some(dir) = std::env::var_os("AH_SANDBOX_TOOLS_DIR").map(PathBuf::from) {
        if let Some(path) = find_shim_library_in_dir(&dir.join("lib"), crate_stem) {
            return Some(path);
        }
    }

    if let Ok(exe) = std::env::current_exe() {
        if let Ok(exe) = exe.canonicalize() {
            if let Some(bin_dir) = exe.parent() {
                // Packaged layout: `<pkg>/bin/ah` next to `<pkg>/lib/<shim>`.
                if let Some(package_dir) = bin_dir.parent() {
                    if let Some(path) =
                        find_shim_library_in_dir(&package_dir.join("lib"), crate_stem)
                    {
                        return Some(path);
                    }
                }
            }
        }
    }

    if let Some(path) = find_shim_library_in_dir(std::path::Path::new("/usr/local/lib"), crate_stem)
    {
        return Some(path);
    }
    if let Some(path) = find_shim_library_in_dir(
        std::path::Path::new("/run/current-system/sw/lib"),
        crate_stem,
    ) {
        return Some(path);
    }

    // Search release first, then debug, across every workspace build root.
    // `profile_roots` honors CARGO_TARGET_DIR: the devshell relocates the build
    // directory out of the source tree, so the in-tree `target/` searched here
    // before was either absent or — worse — a stale copy that would inject an
    // obsolete shim.
    for root in crate::workspace_artifacts::profile_roots(&["release", "debug"]) {
        if let Some(path) = find_shim_library_in_dir(&root, crate_stem) {
            return Some(path);
        }
        if let Some(path) = find_shim_library_in_dir(&root.join("deps"), crate_stem) {
            return Some(path);
        }
    }

    None
}

/// Locate the AgentHarborFS interpose shim library produced by the workspace build.
///
/// On macOS: looks for `libagentharborfs_interpose_shim.dylib`
/// On Windows: looks for `agentharborfs_interpose_shim.dll`
pub(crate) fn find_agentharborfs_interpose_shim() -> Option<std::path::PathBuf> {
    find_shim_library(
        "agentharborfs_interpose_shim",
        "AGENTHARBORFS_INTERPOSE_SHIM_PATH",
    )
}

/// Locate the **sandbox** interpose shim library (`ah-sandbox-interpose-shim`).
///
/// This is a different DLL from [`find_agentharborfs_interpose_shim`]: the AgentHarborFS
/// shim redirects filesystem paths into an AgentHarborFS branch, whereas this one
/// carries the sandbox's network policy (`hooks_net.rs`), process-visibility
/// filtering (`hooks_proc.rs`) and path policy (`hooks_fs.rs`). Both can be
/// injected into the same child; they hook disjoint API families.
///
/// On Windows: looks for `ah_sandbox_interpose_shim.dll`.
#[cfg(target_os = "windows")]
pub(crate) fn find_sandbox_interpose_shim() -> Option<std::path::PathBuf> {
    find_shim_library(
        "ah_sandbox_interpose_shim",
        "AH_SANDBOX_INTERPOSE_SHIM_PATH",
    )
}

/// Resolve the program `CreateProcess` would start for `program`.
///
/// An explicit path is used as-is; a bare name is looked up on `PATH`.
#[cfg(target_os = "windows")]
fn resolve_program_path(program: &str) -> Option<std::path::PathBuf> {
    let candidate = std::path::Path::new(program);
    if candidate.components().count() > 1 {
        Some(candidate.to_path_buf())
    } else {
        which::which(program).ok()
    }
}

/// Rewrite `command` in place so a launcher stub the sandbox cannot hook is
/// replaced by the real executable it would have started.
///
/// Windows cannot load a DLL into a process of a different bitness, so a
/// 32-bit launcher stub (every `scoop` shim is one) would start unhooked and
/// then spawn the real agent — defeating the sandbox entirely. Starting the
/// stub's target directly keeps the whole tree injectable.
///
/// Only rewrites when the stub is genuinely un-injectable AND the resolved
/// target IS injectable, so a working launch is never redirected for no
/// reason. Returns the substitution that was made, for logging.
#[cfg(target_os = "windows")]
pub(crate) fn resolve_unhookable_launcher_stub(
    command: &mut Vec<String>,
) -> Option<(String, String)> {
    use ah_sandbox_windows::launcher_stub::resolve_launcher_stub;
    use ah_sandbox_windows::pe_arch::{executable_arch, host_is_64bit};

    let program = command.first()?.clone();
    let stub_path = resolve_program_path(&program)?;

    // Only intervene when the stub really cannot take the shim.
    let stub_arch = executable_arch(&stub_path).ok().flatten()?;
    if stub_arch.accepts_dll_for_host(host_is_64bit()) {
        return None;
    }

    let resolved = resolve_launcher_stub(&stub_path)?;
    let target_arch = executable_arch(&resolved.program).ok().flatten()?;
    if !target_arch.accepts_dll_for_host(host_is_64bit()) {
        // Target is no better than the stub; leave the command alone so the
        // caller's fail-closed check reports the real problem.
        return None;
    }

    let target_display = resolved.program.display().to_string();
    command[0] = target_display.clone();
    // The stub would have prepended these before the user's own arguments.
    for (offset, arg) in resolved.prepend_args.into_iter().enumerate() {
        command.insert(1 + offset, arg);
    }

    Some((stub_path.display().to_string(), target_display))
}

/// Why the sandbox shim could not be injected into a given program.
///
/// `None` from [`sandbox_shim_injection_blocker`] means injection is expected
/// to work; `Some(reason)` is a human-readable explanation suitable for an
/// error message.
#[cfg(target_os = "windows")]
pub(crate) fn sandbox_shim_injection_blocker(program: &str) -> Option<String> {
    use ah_sandbox_windows::pe_arch::{executable_arch, host_is_64bit};

    let resolved = resolve_program_path(program)?;

    match executable_arch(&resolved) {
        // Not a PE at all (`.bat`/`.cmd` run via `cmd.exe`, or a shebang
        // script). `cmd.exe` matches the host bitness, so injection reaches
        // it and propagates from there.
        Ok(None) => None,
        Ok(Some(arch)) if arch.accepts_dll_for_host(host_is_64bit()) => None,
        Ok(Some(arch)) => Some(format!(
            "`{}` is a {} image but this build of `ah` only ships a {}-bit sandbox \
             shim DLL. Windows cannot load a DLL of a different bitness into a \
             process, so the shim would not be injected and NOTHING would enforce \
             the policy — not for that process and not for anything it spawns \
             (launcher stubs, e.g. every `scoop` shim, are 32-bit and immediately \
             re-launch the real program).",
            resolved.display(),
            match arch {
                ah_sandbox_windows::pe_arch::ExecutableArch::Bits32 => "32-bit".to_string(),
                ah_sandbox_windows::pe_arch::ExecutableArch::Bits64 => "64-bit".to_string(),
                ah_sandbox_windows::pe_arch::ExecutableArch::Unknown(machine) =>
                    format!("unrecognized (IMAGE_FILE_MACHINE 0x{machine:04x})"),
            },
            if host_is_64bit() { 64 } else { 32 },
        )),
        // Unreadable: do not guess. Report it so the caller can fail closed
        // when isolation is mandatory.
        Err(err) => Some(format!(
            "could not read `{}` to determine its architecture ({err}), so it is \
             not possible to confirm the sandbox shim can be injected into it",
            resolved.display()
        )),
    }
}

/// RAII wrapper for a Windows interpose mode `agentharborfs-daemon` instance.
///
/// Owns the spawned child process and its session backstore.  On drop the
/// daemon is killed and waited for (the named-pipe instance dies with it),
/// and only then is the backstore torn down.  Holding this on the stack
/// across the sandbox-child wait ensures the daemon outlives every hooked
/// syscall the child issues, and ensures we never leak a daemon process
/// when the sandbox returns an error mid-way.
///
/// ## Backstore lifecycle
///
/// The backstore is a leased
/// [`agentharborfs_core::session_backstore::SessionBackstore`], not a
/// `tempfile::TempDir`.  The `TempDir` leaked on every path that matters
/// in practice: its `Drop` never runs when `ah` is killed (a nextest
/// timeout, a harness `TerminateProcess`, `Ctrl+C` — Windows has no
/// SIGTERM-style cleanup), and when it does run it swallows the
/// `remove_dir_all` failure caused by a process of the just-closed sandbox
/// job that still holds a file open without `FILE_SHARE_DELETE`.  Nine
/// ~1.9 GB session backstores accumulated that way.  Now:
///
/// - `ah` holds the lease; the daemon attaches to it too
///   (`--backstore-lease`), so a sweep never deletes a backstore that
///   either of them still uses;
/// - the daemon runs in a kill-on-close Job Object owned by this process,
///   so killing `ah` takes the daemon with it instead of orphaning it
///   (an orphaned daemon would hold the lease — correctly — forever);
/// - teardown retries through straggler handles, and whatever it cannot
///   remove stays leased-but-unlocked for the next session's startup
///   sweep ([`allocate_interpose_session_backstore`]).
#[cfg(target_os = "windows")]
struct WindowsInterposeDaemon {
    child: std::process::Child,
    /// Kill-on-close job holding the daemon; dropped after the explicit
    /// kill below, and closed by the kernel if this process dies first.
    _daemon_job: Option<ah_sandbox_windows::job_object::JobObjectContainer>,
    stderr_drain: Option<std::thread::JoinHandle<()>>,
    /// The named-pipe path the daemon listens on (in `\\.\pipe\agentharborfs-...`
    /// form).  Kept for diagnostics and for the env var we hand to the child.
    pipe_name: String,
    /// HostFs root the daemon is started with. Its path-mirrored upper
    /// (`agentharborfs_core::storage::path_mirrored_upper`) is what the shim
    /// uses when a child process must start in an overlay-only current
    /// directory: Windows receives that physical path, while the shim keeps
    /// resolving relative paths against the logical workspace path.
    backstore_root: std::path::PathBuf,
    /// The leased session backstore.  `Option` only so `Drop` can close it
    /// explicitly *after* the daemon is gone.
    backstore: Option<agentharborfs_core::session_backstore::SessionBackstore>,
}

#[cfg(target_os = "windows")]
impl Drop for WindowsInterposeDaemon {
    fn drop(&mut self) {
        // Best-effort terminate.  The daemon doesn't currently support a
        // graceful-shutdown signal on Windows; kill+wait is the cleanest path
        // and matches what `crates/agentharborfs-daemon/tests/windows_fd_open.rs`
        // does for its `DaemonProcess` RAII type.
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(handle) = self.stderr_drain.take() {
            let _ = handle.join();
        }
        // Only now — with the daemon (and, before it, the sandbox job) gone —
        // may the backstore go.  `close` still refuses if some process
        // remains attached to the lease.
        if let Some(backstore) = self.backstore.take() {
            close_interpose_session_backstore(backstore, &self.backstore_root);
        }
    }
}

/// Tear down an interpose session backstore and report what happened.
#[cfg(target_os = "windows")]
fn close_interpose_session_backstore(
    backstore: agentharborfs_core::session_backstore::SessionBackstore,
    root: &std::path::Path,
) {
    use agentharborfs_core::session_backstore::TeardownOutcome;
    match backstore.close() {
        TeardownOutcome::Removed | TeardownOutcome::AlreadyClosed => tracing::debug!(
            target: "ah::sandbox::agentharborfs",
            backstore = %root.display(),
            "Removed interpose session backstore"
        ),
        TeardownOutcome::StillInUse => tracing::warn!(
            target: "ah::sandbox::agentharborfs",
            backstore = %root.display(),
            "Interpose session backstore is still attached by another process; \
             the next session's startup sweep will reclaim it"
        ),
        TeardownOutcome::Retained(err) => tracing::warn!(
            target: "ah::sandbox::agentharborfs",
            backstore = %root.display(),
            error = %err,
            "Could not remove the interpose session backstore; it stays leased \
             so the next session's startup sweep reclaims it"
        ),
    }
}

#[cfg(target_os = "windows")]
fn spawn_stderr_drain(
    mut stderr: std::process::ChildStderr,
    capture: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
) -> std::thread::JoinHandle<()> {
    // The daemon can continue logging after its startup probe succeeds. Keep
    // draining stderr so the child's pipe cannot fill and block request
    // handling, while retaining a bounded prefix for startup diagnostics.
    std::thread::spawn(move || {
        use std::io::Read;

        const MAX_CAPTURED_STDERR: usize = 64 * 1024;
        let mut buf = [0u8; 8192];
        loop {
            match stderr.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if let Ok(mut captured) = capture.lock() {
                        let remaining = MAX_CAPTURED_STDERR.saturating_sub(captured.len());
                        if remaining > 0 {
                            captured.extend_from_slice(&buf[..n.min(remaining)]);
                        }
                    }
                }
                Err(_) => break,
            }
        }
    })
}

/// Spawn an `agentharborfs-daemon` for an interpose-mode sandbox session.
///
/// `workspace_path` is used as the daemon's `--lower-dir`.  The backstore is
/// a `HostFs` root under a freshly-created tempdir.  A unique named pipe
/// (`\\.\pipe\agentharborfs-interpose-<token>-<pid>`) is selected from
/// `cleanup_token` so concurrent sandbox sessions never collide.
///
/// Returns an error (NOT a passthrough) on every failure mode: daemon binary
/// missing, spawn fail, daemon exited before pipe came up.  This matches the
/// `AgentHarborFS.md`:127-134 "no fallback to unhooked syscall" invariant — without
/// the daemon, the shim has nothing to forward to, and a passthrough would
/// silently leak writes to the host.
#[cfg(target_os = "windows")]
fn spawn_windows_interpose_daemon(
    workspace_path: &std::path::Path,
    cleanup_token: &str,
    overlay_paths: &[String],
    blacklist_paths: &[String],
    carveout_paths: &[String],
    branch_dirs: &[std::path::PathBuf],
) -> anyhow::Result<WindowsInterposeDaemon> {
    let daemon_path = find_agentharborfs_daemon_binary().ok_or_else(|| {
        anyhow::anyhow!(
            "AgentHarborFS interpose mode requires `agentharborfs-daemon.exe`, which was not \
             found in target/release, target/debug, or on PATH.\n\
             Build it with: cargo build --release -p agentharborfs-daemon\n\
             (Production builds via `cargo build --release -p ah-cli` do NOT \
             produce the daemon binary by themselves.)"
        )
    })?;

    // Pick a session-unique named pipe.  ah_ipc::to_pipe_name sanitises the
    // characters (anything outside `[A-Za-z0-9._-]` is replaced with `-`) so
    // any cleanup_token shape will produce a legal pipe name.
    let token = cleanup_token
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '-'
            }
        })
        .collect::<String>();
    let pid = std::process::id();
    let pipe_name = format!(r"\\.\pipe\agentharborfs-interpose-{}-{}", token, pid);

    // Backstore root for HostFs mode: a leased session backstore owned by
    // the returned WindowsInterposeDaemon, so it survives until the sandbox
    // child exits and is torn down afterwards — or, if this process is
    // killed first, reclaimed by the next session's startup sweep (see
    // `WindowsInterposeDaemon` for the lifecycle).
    //
    // **Placement matters, and used not to be considered.** This was a bare
    // `tempdir()`, i.e. `%TEMP%` — the user-profile volume. Every clone
    // primitive is intra-volume (`FSCTL_DUPLICATE_EXTENTS_TO_FILE` returns
    // `ERROR_NOT_SAME_DEVICE` across volumes:
    // <https://learn.microsoft.com/windows/win32/api/winioctl/ni-winioctl-fsctl_duplicate_extents_to_file>),
    // so on any host whose workspace is on a different volume from
    // `%TEMP%` — the normal shape of a Windows dev box, and doubly so with
    // a ReFS Dev Drive — the first rung of the copy-up ladder specified in
    // `AgentHarborFS-Core.md` § "Interpose / FD forwarding control-plane"
    // was unreachable by construction. Every interposed first open paid
    // O(bytes).
    //
    // `backstore_placement_for_workspace` picks the workspace's own volume
    // when that volume supports block cloning, and reports which it chose;
    // the session's own backstore is then a leased directory *inside* that
    // base, on the volume that can clone.
    let placement = agentharborfs_core::config::backstore_placement_for_workspace(workspace_path);
    let backstore = allocate_interpose_session_backstore(&placement.base)?;
    let backstore_root_buf = backstore.root().to_path_buf();
    let backstore_root = backstore_root_buf.as_path();
    tracing::info!(
        target: "ah::sandbox::agentharborfs",
        backstore = %backstore_root.display(),
        clone_capable = placement.clone_capable,
        placement_reason = placement.reason.as_str(),
        "AgentHarborFS interpose backstore placement"
    );

    tracing::info!(
        target: "ah::sandbox::agentharborfs",
        daemon = %daemon_path.display(),
        pipe = %pipe_name,
        lower_dir = %workspace_path.display(),
        backstore = %backstore_root.display(),
        "Spawning agentharborfs-daemon for interpose sandbox session"
    );

    let mut cmd = std::process::Command::new(&daemon_path);
    cmd.arg(&pipe_name)
        .arg("--lower-dir")
        .arg(workspace_path)
        .arg("--backstore-mode")
        .arg("HostFs")
        .arg("--backstore-root")
        .arg(backstore_root)
        // The daemon attaches to the session's lease so a sweep in any other
        // process can never reclaim the backstore while the daemon runs,
        // even if this `ah` has died (see `WindowsInterposeDaemon`).
        .arg("--backstore-lease")
        .arg(backstore.lease_path());
    // Forward the sandbox launcher's `--overlay` set so the daemon's
    // `classify_path` returns `OverlayBackedCache` for reads/writes to
    // those paths — the shim's `is_overlay_cache` predicate reroutes
    // them through `nt_fd_open_via_daemon`, which relies on this
    // classification for the read (host) / write (backstore) split
    // per spec §5.2 row 2.
    for overlay in overlay_paths {
        cmd.arg("--overlay-path").arg(overlay);
    }
    // The blacklist and the `--mount-rw` carve-outs too: the shim classifies
    // every path it sees against them, but the targets of links stored in
    // the branch are resolved by the daemon alone, which must classify them
    // the same way — a link to a blacklisted file denied, a link to a
    // carve-out writable (Windows-Sandbox-Transparency M3).
    for blacklisted in blacklist_paths {
        cmd.arg("--blacklist-path").arg(blacklisted);
    }
    for carveout in carveout_paths {
        cmd.arg("--carveout-path").arg(carveout);
    }
    // Directories the branch holds from its start — the session's TMP
    // directory — made by the daemon in the branch before it listens, so
    // never on the host workspace (`Local-Sandboxing-on-Windows.md` § 5.1
    // "The session's temporary directory").
    for dir in branch_dirs {
        cmd.arg("--branch-dir").arg(dir);
    }
    // When AH_AGENTHARBORFS_DAEMON_DEBUG_LOG is set to a directory path, enable
    // verbose daemon logging into that directory.  This is a diagnostic-only
    // knob — production runs leave it unset and the daemon stays quiet.
    if let Ok(log_dir) = std::env::var("AH_AGENTHARBORFS_DAEMON_DEBUG_LOG") {
        cmd.arg("--log-level").arg("debug").arg("--log-dir").arg(log_dir);
    }
    cmd.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::piped());

    let mut child = cmd.spawn().with_context(|| {
        format!(
            "failed to spawn agentharborfs-daemon at {}",
            daemon_path.display()
        )
    })?;
    let daemon_job = contain_interpose_daemon(&child, &pipe_name);
    let daemon_stderr = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut stderr_drain = child
        .stderr
        .take()
        .map(|stderr| spawn_stderr_drain(stderr, daemon_stderr.clone()));

    // Wait for the daemon to either (a) come up and start listening on the
    // pipe, or (b) exit early with a startup error.  We probe the pipe via
    // `WaitNamedPipeW` because it does NOT consume a pipe instance — unlike
    // `CreateFileW`, which would steal the very first connection slot from
    // the about-to-be-launched sandbox child.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        // If the daemon exited, capture stderr and bail with a useful error.
        match child.try_wait() {
            Ok(Some(status)) => {
                if let Some(handle) = stderr_drain.take() {
                    let _ = handle.join();
                }
                let stderr = daemon_stderr
                    .lock()
                    .map(|buf| String::from_utf8_lossy(&buf).into_owned())
                    .unwrap_or_default();
                anyhow::bail!(
                    "agentharborfs-daemon exited with status {} before its named pipe came up.\n\
                     stderr:\n{}",
                    status,
                    stderr
                );
            }
            Ok(None) => { /* still running */ }
            Err(e) => {
                anyhow::bail!("failed to poll agentharborfs-daemon status: {}", e);
            }
        }

        if wait_named_pipe(&pipe_name, std::time::Duration::from_millis(50)) {
            tracing::debug!(
                target: "ah::sandbox::agentharborfs",
                pipe = %pipe_name,
                "agentharborfs-daemon pipe is accepting connections"
            );
            break;
        }

        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            anyhow::bail!(
                "Timed out after 5s waiting for agentharborfs-daemon's named pipe `{}` \
                 to come up.  The daemon process did not exit; it may be stuck. \
                 Check the daemon binary or rebuild with `cargo build --release -p agentharborfs-daemon`.",
                pipe_name
            );
        }
    }

    Ok(WindowsInterposeDaemon {
        child,
        _daemon_job: daemon_job,
        stderr_drain,
        pipe_name,
        backstore_root: backstore_root.to_path_buf(),
        backstore: Some(backstore),
    })
}

/// Reclaim stale session backstores under `base`, then allocate this
/// session's leased backstore in `<base>/interpose-sessions`.
///
/// The sweep is what makes a killed session's backstore reclaimable at all:
/// nothing runs in a process that was `TerminateProcess`-ed, so its
/// successor has to clean up after it.  It only ever removes backstores
/// whose lease no live process holds (see
/// `agentharborfs_core::session_backstore`), so running it on every
/// session start is safe next to any number of concurrent sessions.
#[cfg(target_os = "windows")]
fn allocate_interpose_session_backstore(
    base: &std::path::Path,
) -> anyhow::Result<agentharborfs_core::session_backstore::SessionBackstore> {
    use agentharborfs_core::session_backstore::{
        INTERPOSE_SESSION_PREFIX, INTERPOSE_SESSIONS_DIR, SessionBackstore, sweep_backstore_base,
        sweep_stale_sessions,
    };

    let report = sweep_backstore_base(base);
    if !report.reclaimed.is_empty() || !report.failed.is_empty() {
        tracing::info!(
            target: "ah::sandbox::agentharborfs",
            base = %base.display(),
            reclaimed = report.reclaimed.len(),
            live = report.live.len(),
            failed = report.failed.len(),
            "Swept stale AgentHarborFS session backstores"
        );
    }

    let session_base = base.join(INTERPOSE_SESSIONS_DIR);
    match SessionBackstore::create_in(&session_base, INTERPOSE_SESSION_PREFIX) {
        Ok(backstore) => Ok(backstore),
        Err(e) => {
            // Never fail the session over backstore *placement*: fall back
            // to the historical `%TEMP%` location and say loudly that
            // copy-up will byte-copy. A silent fallback here is precisely
            // how the original defect stayed invisible.  The fallback is
            // leased and swept exactly like the primary location.
            tracing::warn!(
                target: "ah::sandbox::agentharborfs",
                session_base = %session_base.display(),
                error = %e,
                "Could not create the interpose backstore under the selected \
                 base; falling back to %TEMP% (copy-up will byte-copy, not clone)"
            );
            let fallback = std::env::temp_dir().join("agent-harbor").join(INTERPOSE_SESSIONS_DIR);
            let _ = sweep_stale_sessions(&fallback);
            SessionBackstore::create_in(&fallback, INTERPOSE_SESSION_PREFIX)
                .context("create AgentHarborFS interpose session backstore")
        }
    }
}

/// Put the interpose daemon in a kill-on-close Job Object owned by this
/// process, so the daemon dies with `ah` however `ah` dies.
///
/// Without it, killing `ah` orphaned the daemon: it serves its pipe forever,
/// keeps its (now useless) backstore attached, and — correctly — blocks the
/// sweep from ever reclaiming it.  Failure to contain is logged, not fatal:
/// the daemon's own lease attachment still keeps every sweep away from a
/// backstore it uses, so correctness never depends on the job.
#[cfg(target_os = "windows")]
fn contain_interpose_daemon(
    child: &std::process::Child,
    pipe_name: &str,
) -> Option<ah_sandbox_windows::job_object::JobObjectContainer> {
    use ah_sandbox_windows::job_object::{JobObjectConfig, JobObjectContainer};
    use std::os::windows::io::AsRawHandle as _;

    let job = match JobObjectContainer::create(
        &format!("ah-interpose-daemon-{}", child.id()),
        &JobObjectConfig::default(),
    ) {
        Ok(job) => job,
        Err(e) => {
            tracing::warn!(
                target: "ah::sandbox::agentharborfs",
                pipe = %pipe_name,
                error = %e,
                "Could not create a Job Object for agentharborfs-daemon; it will \
                 outlive this process if this process is killed"
            );
            return None;
        }
    };
    // SAFETY: `child` owns a valid process handle for the duration of this
    // call; the job records the process, it does not take the handle.
    match unsafe { job.assign_process(child.as_raw_handle() as _) } {
        Ok(()) => Some(job),
        Err(e) => {
            tracing::warn!(
                target: "ah::sandbox::agentharborfs",
                pipe = %pipe_name,
                error = %e,
                "Could not assign agentharborfs-daemon to its Job Object; it will \
                 outlive this process if this process is killed"
            );
            None
        }
    }
}

/// Block for up to `timeout` waiting for a named-pipe server instance to
/// become available, WITHOUT consuming one.  Returns true if an instance is
/// ready; false otherwise.
///
/// `WaitNamedPipeW` is the canonical "is the server listening yet?" probe on
/// Windows — it returns success as soon as a `ConnectNamedPipe` call is
/// outstanding on the server side, without performing the actual client-side
/// `CreateFileW` open.  This means we can poll for daemon readiness from the
/// CLI without burning the first pipe instance that the sandbox child needs.
#[cfg(target_os = "windows")]
fn wait_named_pipe(pipe_name: &str, timeout: std::time::Duration) -> bool {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn WaitNamedPipeW(lpNamedPipeName: *const u16, nTimeOut: u32) -> i32;
    }

    let wide: Vec<u16> = OsStr::new(pipe_name).encode_wide().chain(std::iter::once(0)).collect();
    let timeout_ms = timeout.as_millis().min(u32::MAX as u128) as u32;
    let ok = unsafe { WaitNamedPipeW(wide.as_ptr(), timeout_ms) };
    ok != 0
}

/// Build the per-session [`InterposeSafetyNet`] plan for the
/// `agentharborfs-interpose` sandbox launch path, honouring the
/// `AGENTHARBORFS_INTERPOSE_SAFETY_NET` env-var override.
///
/// In `agentharborfs-interpose` mode the shim's hook coverage IS the primary
/// isolation mechanism — every path-level Win32/NT call is intercepted
/// and forwarded to the AgentHarborFS daemon (see `AgentHarborFS.md`:127-134 and
/// `Windows-FS-Hooks.md`).  This safety net only exists as defense
/// in depth: if some future hook-coverage regression lets an unhooked
/// syscall through, the per-process device map redirects the
/// workspace's drive letter to an unreachable NT target so the call
/// resolves to nothing instead of touching the host workspace.
///
/// **Subst is NOT the primary mechanism in interpose mode** — the
/// shim's hook coverage is.  If subst were primary, we'd be in WinFsp
/// mode (`--fs-snapshots agentharborfs` on Windows), where the WinFsp adapter
/// is the kernel-enforced mount and the safety-net subst is the
/// actual data path.
///
/// Defaults ON for every `agentharborfs-interpose` session.  Tests can
/// disable it by exporting `AGENTHARBORFS_INTERPOSE_SAFETY_NET=0` (or
/// `false`/`off`/`no`), which causes the leak-test invariants to
/// surface real hook-coverage regressions instead of being masked by
/// the safety net.  See M4 of
/// `milestones/AgentHarborFS/Windows-Interpose-Parity.milestones.org`.
///
/// Returns `None` when the safety net is explicitly disabled or when
/// the workspace path lacks a usable drive letter (e.g. UNC root,
/// `\\?\` extended-length with no drive component) — in the latter
/// case the device map has nothing to redirect and the hook coverage
/// still applies.
/// Whether an `agentharborfs-interpose` session may install a per-process
/// device map at all.
///
/// Defaults ON.  `AGENTHARBORFS_INTERPOSE_SAFETY_NET=0` (or
/// `false`/`off`/`no`/`disabled`) switches it OFF so the shim's hook
/// coverage becomes the sole isolation mechanism for that session — which
/// is what makes the leak tests able to surface a real hook-coverage
/// regression instead of having it absorbed by the device map.  See M4 of
/// `milestones/AgentHarborFS/Windows-Interpose-Parity.milestones.org` and
/// `e2e_windows_sandbox_interpose_no_safety_net_still_isolates`.
///
/// Consulted by BOTH interpose device-map variants — the AgentHarborFS-overlay
/// redirect (the production default) and the legacy unreachable-target
/// safety net — so the override cannot be bypassed by whichever variant
/// happens to be selected.
/// Is `value` one of the conventional "switched off" spellings this codebase
/// accepts for a boolean environment variable?
///
/// Shared by [`interpose_device_map_enabled`] and the
/// `AGENTHARBORFS_INTERPOSE_PASSTHROUGH_RESPELL` producer so the two overrides
/// cannot drift apart on, say, whether `disabled` counts. `None` (variable
/// absent) is NOT disabled — each caller decides its own default.
#[cfg(target_os = "windows")]
fn env_value_is_disabled(value: &Option<String>) -> bool {
    match value {
        Some(v) => matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "off" | "no" | "disabled"
        ),
        None => false,
    }
}

/// Delegates to the provider's
/// [`ah_fs_snapshots::agentharborfs::windows_interpose_safety_net_enabled`],
/// which is the single source of truth for this decision.
///
/// It has to be shared rather than duplicated: the provider uses the same
/// answer to decide whether to **mount a WinFsp volume at all** (the
/// device map's redirect target, and the T8 per-file fallback target),
/// and the launcher uses it to decide whether to **install the map**. A
/// launcher that installs no map against a provider that mounted anyway
/// pays for a host process, a second `FsCore` with a disjoint upper
/// layer, and a branch nothing resolves through — which is exactly the
/// state `docs/AgentHarborFS-Overhead-Research-Log.md` recorded, because
/// the two decisions used to live in different files.
#[cfg(target_os = "windows")]
fn interpose_device_map_enabled() -> bool {
    let enabled = ah_fs_snapshots::windows_interpose_safety_net_enabled();
    if !enabled {
        tracing::info!(
            target: "ah::sandbox::agentharborfs",
            "AGENTHARBORFS_INTERPOSE_SAFETY_NET is disabled (env override); \
             the shim's hook coverage is the sole isolation mechanism \
             for this session — leak tests will catch any regression."
        );
    }
    enabled
}

#[cfg(target_os = "windows")]
fn build_interpose_safety_net(
    workspace_path: &std::path::Path,
    cleanup_token: &str,
) -> Option<ah_sandbox_windows::InterposeSafetyNet> {
    if !interpose_device_map_enabled() {
        return None;
    }

    // Extract the workspace's DOS drive letter (e.g. `D:`).  The path
    // may already be in `\\?\D:\...` extended-length form; strip the
    // prefix before sniffing the first two bytes.  UNC paths
    // (`\\server\share\...`) have no drive letter, so we just skip the
    // safety net in that case — the device-map approach doesn't apply.
    let raw = workspace_path.to_string_lossy();
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(raw.as_ref());
    let bytes = stripped.as_bytes();
    if bytes.len() < 2 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' {
        tracing::warn!(
            target: "ah::sandbox::agentharborfs",
            workspace = %workspace_path.display(),
            "Workspace path has no DOS drive letter; skipping safety-net \
             device map (interpose hook coverage remains in effect)."
        );
        return None;
    }
    let drive_letter = bytes[0].to_ascii_uppercase() as char;
    let drive = format!("{drive_letter}:");

    let sanitized_token: String = cleanup_token
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let session_id = format!("safety-net-{sanitized_token}-{}", std::process::id());
    let unreachable_target = ah_sandbox_windows::safety_net_unreachable_target(&session_id);

    Some(ah_sandbox_windows::InterposeSafetyNet {
        drive,
        unreachable_target,
        session_id,
    })
}

/// The uppercase DOS drive spelling (`"D:"`) of `p`, or `None` when `p`
/// has no drive-letter prefix — a UNC path, or a `\\?\` extended-length
/// path whose next component is not a drive.
///
/// Shared by the device-map builder and the T8 KBP-fallback permission
/// hand-over so the two cannot disagree about which drive the workspace
/// is on. A disagreement would either withhold the permission from a
/// session that has a map or, worse, hand it to one that does not — and
/// the second case is a sandbox escape, which is why this is one function
/// rather than two similar expressions.
#[cfg(target_os = "windows")]
fn workspace_drive_letter(p: &std::path::Path) -> Option<String> {
    let raw = p.to_string_lossy();
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(raw.as_ref());
    let bytes = stripped.as_bytes();
    if bytes.len() < 2 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' {
        None
    } else {
        Some(format!("{}:", (bytes[0] as char).to_ascii_uppercase()))
    }
}

/// The branch's view of drive `drive` (`"C:"`), a sibling of the branch root
/// named by [`agentharborfs_core::config::other_drive_view_name`]:
/// `<mount>\branches\<id>` → `<mount>\branches\<id>@C`.
///
/// `None` when `branch_root` is not `<mount>\branches\<id>` or `drive` is
/// not a drive spelling — the WinFsp host only resolves the view under
/// `\branches\` (`resolve_winfsp_path` in `agentharborfs-winfsp-host`).
#[cfg(target_os = "windows")]
fn other_drive_view_root(branch_root: &std::path::Path, drive: &str) -> Option<std::path::PathBuf> {
    let branches = branch_root.parent()?;
    if !branches.file_name()?.to_str()?.eq_ignore_ascii_case("branches") {
        return None;
    }
    let id = branch_root.file_name()?.to_str()?;
    let letter = drive.strip_suffix(':').filter(|l| l.len() == 1)?.chars().next()?;
    let name = agentharborfs_core::config::other_drive_view_name(id, letter)?;
    Some(branches.join(name))
}

/// Build the per-process WinFsp overlay device-map plan for an AgentHarborFS
/// WinFsp sandbox launch.
///
/// Computes:
/// - `drive`: the workspace's DOS drive letter (e.g. `"D:"`)
/// - `overlay_target`: the AgentHarborFS branch root in NT-object form
///   (e.g. `\??\C:\Users\u\AppData\Local\AgentHarbor\agentharborfs\branches\<id>`).
///   This is derived by walking up `exec_path` by the same number of
///   path components as the workspace's drive-relative components.
/// - `session_id`: unique per-launch identifier for the device-map
///   directory in `\??\`.
///
/// Returns `None` if `workspace_path` lacks a usable drive letter (UNC,
/// `\\?\` extended-length without drive) or if the branch root cannot
/// be derived from the exec_path / workspace_path pair.
///
/// See `specs/AgentHarborFS/AgentHarborFS-Per-process-FS-mounts.md` for the
/// architectural rationale: with the workspace-prefix layout active
/// in the WinFsp host, the branch contains the workspace at its drive-
/// shaped path (e.g. `<branch-root>\ah\dev\agent-harbor\foo.txt`), so
/// pointing `D:` → `<branch-root>` makes `D:\ah\dev\agent-harbor\foo.txt`
/// resolve through the overlay transparently.
#[cfg(target_os = "windows")]
fn build_winfsp_overlay_device_map(
    workspace_path: &std::path::Path,
    exec_path: &std::path::Path,
    cleanup_token: &str,
    extra_policy_paths: &[std::path::PathBuf],
) -> Option<ah_sandbox_windows::WinFspOverlayDeviceMap> {
    let drive = match workspace_drive_letter(workspace_path) {
        Some(d) => d,
        None => {
            tracing::warn!(
                target: "ah::sandbox::agentharborfs",
                workspace = %workspace_path.display(),
                "Workspace path has no DOS drive letter; skipping WinFsp overlay \
                 device map.  The child will be launched at the WinFsp backing \
                 path instead — this is a spec violation but the only safe path \
                 when no drive-letter redirection is possible."
            );
            return None;
        }
    };

    // Count drive-relative path components of the workspace.  For
    // `D:\ah\dev\agent-harbor` that's `["ah","dev","agent-harbor"]` →
    // length 3.  We walk up `exec_path` by this many parents to find
    // the branch root.
    use std::path::Component;
    let rel_count = workspace_path
        .components()
        .filter(|c| matches!(c, Component::Normal(_)))
        .count();
    let mut branch_root = exec_path.to_path_buf();
    for i in 0..rel_count {
        match branch_root.parent() {
            Some(p) => branch_root = p.to_path_buf(),
            None => {
                tracing::warn!(
                    target: "ah::sandbox::agentharborfs",
                    workspace = %workspace_path.display(),
                    exec_path = %exec_path.display(),
                    step = i,
                    "Cannot derive WinFsp branch root: exec_path has fewer \
                     parent levels than workspace has drive-relative \
                     components.  Skipping overlay device map."
                );
                return None;
            }
        }
    }

    // Device-absolute (`\Device\HarddiskVolumeN\…`), NOT `\??\…`: the
    // object manager resolves `\??\` against the *calling process's*
    // device map, which inside the child is the private directory we
    // are building.  A `\??\C:\…` target therefore re-enters our own
    // redirect whenever the workspace drive and the mount drive are the
    // same letter.  See `nt_device_target_for_win32_path`.
    let overlay_target = ah_sandbox_windows::nt_device_target_for_win32_path(&branch_root);
    // The AgentHarborFS `cleanup_token` on Windows takes the form
    // `agentharborfs:fuse:<branch-id>:<mount-root>` (see `ah_fs_snapshots::agentharborfs`),
    // which embeds the drive letter `C:` and its `\` separators. Feeding it
    // verbatim into `sandbox_device_map_directory` trips the
    // "session_id must not contain path separators or NUL bytes" guard the
    // per-process device-map validator raises. Sanitize the same way
    // `build_interpose_safety_net` above does: keep only alnum / `_` / `-`,
    // collapsing every other char to `_`. This yields a stable per-launch
    // identifier that still round-trips through the validator.
    let sanitized_token: String = cleanup_token
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let session_id = format!("winfsp-overlay-{sanitized_token}-{}", std::process::id());

    // Build the drive map.  The workspace drive is first
    // (conventionally — order is not semantic) and points at the branch
    // root, which is shaped like that drive.  Every additional drive
    // surfaced by the spec §5.2 path classes (`--mount-rw`, `--overlay`,
    // `--blacklist`) is redirected too, so its policy entries are enforced
    // by the AgentHarborFS branch (via `agentharborfs_core::PathPolicyConfig`)
    // for every process, hooked or not — but each to the branch's view of
    // **that** drive, `<mount>\branches\<id>@<L>`
    // (`agentharborfs_core::config::other_drive_view_name`), whose paths
    // pass through to `<L>:` itself.
    //
    // Pointing them at the branch root as well — as this did until
    // 2026-10-03 — passes a second drive's paths through to the
    // WORKSPACE's drive: with the workspace on `D:` and a carve-out on
    // `C:`, `C:\Windows\System32\…` became `D:\Windows\System32\…`, and
    // no process could start (`STATUS_DLL_NOT_FOUND`).  Regression:
    // `e2e_windows_sandbox_roots_on_two_drives_run_like_one`.
    let mut drives: Vec<ah_sandbox_windows::WinFspOverlayDriveRedirect> = Vec::new();
    drives.push(ah_sandbox_windows::WinFspOverlayDriveRedirect {
        drive: drive.clone(),
        overlay_target: overlay_target.clone(),
    });
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    seen.insert(drive.clone());
    for path in extra_policy_paths {
        if let Some(d) = workspace_drive_letter(path) {
            if seen.insert(d.clone()) {
                let Some(view) = other_drive_view_root(&branch_root, &d) else {
                    // Only reachable if the branch root is not
                    // `<mount>\branches\<id>`; then there is no view to
                    // point the drive at, and pointing it anywhere else is
                    // the defect above.  No map rather than a wrong one —
                    // the same answer as an underivable branch root.
                    tracing::warn!(
                        target: "ah::sandbox::agentharborfs",
                        branch_root = %branch_root.display(),
                        drive = %d,
                        "Cannot derive the branch's view of a second drive: the branch \
                         root is not `<mount>\\branches\\<id>`.  Skipping overlay \
                         device map."
                    );
                    return None;
                };
                drives.push(ah_sandbox_windows::WinFspOverlayDriveRedirect {
                    drive: d,
                    overlay_target: ah_sandbox_windows::nt_device_target_for_win32_path(&view),
                });
            }
        }
    }

    Some(ah_sandbox_windows::WinFspOverlayDeviceMap { drives, session_id })
}

/// Locate the `agentharborfs-daemon` executable produced by the workspace build.
///
/// Windows interpose mode spawns a per-session daemon that owns the named pipe
/// the shim DLL connects to.  We search:
///   1. `target/release/agentharborfs-daemon[.exe]`
///   2. `target/debug/agentharborfs-daemon[.exe]`
///   3. `agentharborfs-daemon` on `PATH` (via `which`).
///
/// Returns `None` when the binary is not present.  The CLI fails loudly in
/// that case rather than degrading to an unhooked passthrough, per the
/// `AgentHarborFS.md` "no fallback to unhooked syscall" invariant.
#[cfg(target_os = "windows")]
pub(crate) fn find_agentharborfs_daemon_binary() -> Option<std::path::PathBuf> {
    let exe_name = "agentharborfs-daemon.exe";

    // Honors CARGO_TARGET_DIR; see crate::workspace_artifacts.
    for root in crate::workspace_artifacts::profile_roots(&["release", "debug"]) {
        let candidate = root.join(exe_name);
        if candidate.exists() {
            return Some(candidate);
        }
    }

    // Fall back to PATH lookup.
    if let Ok(path) = which::which("agentharborfs-daemon") {
        return Some(path);
    }
    None
}

/// Locate the command-trace shim cdylib for syscall tracing.
///
/// Search order:
/// 1. `AH_CMDTRACE_SHIM_PATH` (explicit override)
/// 2. The shim already loaded into this process
///    ([`ah_command_trace_proto::shim_artifact::loaded_in_process`]): the
///    sandboxed child inherits it by propagation anyway, so naming the same
///    file keeps it to one copy (`specs/Command-Execution-Tracing.md`,
///    "Several copies of the shim")
/// 3. Direct path in target/<profile>/
/// 4. The workspace `target/<profile>/deps/`
#[cfg(target_os = "macos")]
fn find_command_trace_shim() -> Option<std::path::PathBuf> {
    use std::path::PathBuf;

    // 1. Explicit override via environment variable
    if let Ok(path) = std::env::var("AH_CMDTRACE_SHIM_PATH") {
        let candidate = PathBuf::from(path);
        if candidate.is_file() {
            return Some(candidate);
        }
    }

    // 2. The shim this process already runs under.
    if let Some(loaded) = ah_command_trace_proto::shim_artifact::loaded_in_process() {
        return Some(loaded);
    }

    // 3/4. The workspace build roots, honoring CARGO_TARGET_DIR (see
    // crate::workspace_artifacts). The stable linked name first, then Cargo's
    // hash-suffixed copy under deps/, which is the only copy present when the
    // shim has not been re-linked under its stable name.
    let profile = std::env::var("PROFILE").unwrap_or_else(|_| "debug".into());
    let roots = crate::workspace_artifacts::profile_roots(&[profile.as_str()]);

    for root in &roots {
        let direct = root.join("libah_command_trace_shim.dylib");
        if direct.exists() {
            return Some(direct);
        }
    }

    for root in &roots {
        let deps_dir = root.join("deps");
        if let Ok(entries) = std::fs::read_dir(&deps_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if let Some(name) = path.file_name().and_then(std::ffi::OsStr::to_str) {
                    if name.starts_with("libah_command_trace_shim") && name.ends_with(".dylib") {
                        return Some(path);
                    }
                }
            }
        }
    }

    None
}

/// Configuration for macOS sandbox
#[cfg(target_os = "macos")]
#[derive(Debug)]
pub struct MacosSandboxConfig {
    pub sbpl_builder: SbplBuilder,
    pub working_dir: Option<PathBuf>,
}

/// Create a sandbox instance configured from CLI parameters (non-Linux stub)
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
#[allow(clippy::too_many_arguments)]
pub fn create_sandbox_from_args(
    _allow_network: bool,
    _allow_containers: bool,
    _allow_kvm: bool,
    _seccomp: bool,
    _seccomp_debug: bool,
    _mount_rw: &[PathBuf],
    _overlay: &[PathBuf],
    _working_dir: Option<&Path>,
) -> Result<()> {
    Err(anyhow::anyhow!(
        "Sandbox functionality is only available on Linux and macOS"
    ))
}

fn cleanup_prepared_workspace(
    workspace_path: &Path,
    provider_kind: SnapshotProviderKind,
    cleanup_token: &str,
) {
    if provider_kind == SnapshotProviderKind::Disable {
        // No provider resources were allocated; nothing to clean up.
        return;
    }

    // Select provider based on provider_kind (set at workspace preparation time).
    // Don't use filesystem auto-detection — on ZFS hosts, provider_for() would
    // always return ZFS even for git/btrfs/agentharborfs workspaces.
    let provider: Result<Box<dyn ah_fs_snapshots_traits::FsSnapshotProvider>, _> =
        match provider_kind {
            SnapshotProviderKind::Git => Ok(Box::new(ah_fs_snapshots::GitProvider::new())),
            SnapshotProviderKind::Zfs => Ok(Box::new(ah_fs_snapshots::ZfsProvider::new())),
            SnapshotProviderKind::Btrfs => Ok(Box::new(ah_fs_snapshots::BtrfsProvider::new())),
            SnapshotProviderKind::AgentHarborFs => {
                Ok(Box::new(ah_fs_snapshots::AgentHarborFsProvider::new()))
            }
            _ => {
                // Unknown provider — fall back to token prefix, then auto-detection.
                if cleanup_token.starts_with("git:") {
                    Ok(Box::new(ah_fs_snapshots::GitProvider::new()))
                } else if cleanup_token.starts_with("zfs:") {
                    Ok(Box::new(ah_fs_snapshots::ZfsProvider::new()))
                } else if cleanup_token.starts_with("btrfs:") {
                    Ok(Box::new(ah_fs_snapshots::BtrfsProvider::new()))
                } else if cleanup_token.starts_with("agentharborfs:") {
                    Ok(Box::new(ah_fs_snapshots::AgentHarborFsProvider::new()))
                } else {
                    ah_fs_snapshots::provider_for(workspace_path)
                        .map(|p| p as Box<dyn ah_fs_snapshots_traits::FsSnapshotProvider>)
                }
            }
        };

    match provider {
        Ok(provider) => {
            if let Err(err) = provider.cleanup(cleanup_token) {
                tracing::warn!(
                    cleanup_token = cleanup_token,
                    error = %ErrorChain(&err),
                    "Failed to cleanup sandbox workspace"
                );
            }
        }
        Err(err) => {
            tracing::warn!(
                error = %ErrorChain(&err),
                "Unable to clean up sandbox workspace (provider lookup failed)"
            );
        }
    }
}

#[cfg(any(test, target_os = "linux"))]
fn set_child_pwd_to_working_dir(env_vars: &mut Vec<(String, String)>, working_dir: &Path) {
    // The Unix AgentHarborFS interpose shim initializes AT_FDCWD tracking from
    // PWD to avoid reentrant getcwd/stat calls while hooks are active.
    // Keep that logical cwd aligned with the sandbox launcher cwd.
    //
    // Delegates to the shared seam so this rule has one spelling repo-wide; see
    // `ah_core::child_working_dir` for why cwd and PWD must move together.
    ah_core::child_working_dir::set_child_pwd_env_var(env_vars, working_dir);
}

/// The longest `PATH` value `cmd.exe` can still search, in characters.
///
/// `cmd.exe` caps a command line and a variable expansion at 8191
/// characters (<https://learn.microsoft.com/en-us/troubleshoot/windows-client/shell-experience/command-line-string-limitation>),
/// and its command search gives up *entirely* — every bare name, even
/// `ping` in System32, reports "is not recognized" — once `PATH` is longer.
/// Measured 2026-10-13: an 8191-character `PATH` still resolves `ping`, an
/// 8192-character one does not. Used only for diagnostics: the sandbox
/// hands its child the host's `PATH` (§ 1.2 of
/// `specs/Sandboxing/Local-Sandboxing-on-Windows.md`) and never truncates it.
#[cfg(windows)]
const CMD_EXE_MAX_SEARCHABLE_PATH_CHARS: usize = 8191;

/// Prepend `dir` to the `PATH` variable in `env_vars`, the environment a
/// sandboxed child will receive.
///
/// `windows` selects the platform's rules (a parameter rather than
/// `cfg!(windows)` so both sets are unit-tested on every host):
///
/// - **Variable names are case-insensitive on Windows**
///   (<https://learn.microsoft.com/en-us/windows/win32/procthread/environment-variables>).
///   A parent started from Explorer, `cmd.exe` or PowerShell carries the
///   variable as `Path`, not `PATH`. Matching only `PATH` used to miss it,
///   so the child received *two* entries — `Path=<host PATH>` and
///   `PATH=<dir>` — and which one a program saw depended on how it read its
///   environment block. The existing variable is updated in place, under the
///   parent's own spelling, and any other spelling of it is dropped.
/// - **An entry is never duplicated.** When `dir` is already on `PATH`
///   (under any spelling the platform's search treats as the same
///   directory), that occurrence is moved to the front rather than a second
///   copy added. Lookup order is identical — the first occurrence wins
///   either way — and the child's `PATH` stays exactly as long as the
///   host's, so the sandbox cannot be what pushes it past `cmd.exe`'s
///   search limit (`CMD_EXE_MAX_SEARCHABLE_PATH_CHARS`).
fn prepend_to_path_env_var(env_vars: &mut Vec<(String, String)>, dir: &str, windows: bool) {
    let is_path_name = |name: &str| {
        if windows {
            name.eq_ignore_ascii_case("PATH")
        } else {
            name == "PATH"
        }
    };
    let Some(index) = env_vars.iter().position(|(name, _)| is_path_name(name)) else {
        env_vars.push(("PATH".to_string(), dir.to_string()));
        return;
    };
    let name = env_vars[index].0.clone();
    let new_value = prepend_path_list_entry(&env_vars[index].1, dir, windows);
    // Drop every spelling of the variable, then re-add it once under the
    // parent's own name at its original position.
    env_vars.retain(|(key, _)| !is_path_name(key));
    env_vars.insert(index.min(env_vars.len()), (name, new_value));
}

/// `dir` followed by the entries of the search-path list `existing` that do
/// not name the same directory (see [`prepend_to_path_env_var`]). Empty
/// entries are kept: on Unix an empty entry means the current directory.
fn prepend_path_list_entry(existing: &str, dir: &str, windows: bool) -> String {
    // Windows' separator is `;` and Unix's `:` — a hard-coded `:` once fused
    // the prepended entry with the first real Windows entry and dropped it
    // from the search.
    let sep = if windows { ';' } else { ':' };
    if existing.is_empty() {
        return dir.to_string();
    }
    let key = |entry: &str| path_list_entry_key(entry, windows);
    let dir_key = key(dir);
    let mut out = String::with_capacity(dir.len() + 1 + existing.len());
    out.push_str(dir);
    for entry in existing.split(sep) {
        if !entry.is_empty() && key(entry) == dir_key {
            continue;
        }
        out.push(sep);
        out.push_str(entry);
    }
    out
}

/// The form under which the platform's search treats two `PATH` entries as
/// the same directory: on Windows, case-insensitive, with `/` and `\`
/// equivalent and trailing separators ignored; on Unix, byte-exact apart
/// from trailing `/`.
fn path_list_entry_key(entry: &str, windows: bool) -> String {
    if windows {
        let normalized = entry.replace('/', "\\").to_ascii_lowercase();
        let trimmed = normalized.trim_end_matches('\\');
        // `C:\` must not become `C:`, which is drive-relative (the current
        // directory on C:), i.e. a different entry.
        if trimmed.is_empty() || trimmed.ends_with(':') {
            normalized
        } else {
            trimmed.to_string()
        }
    } else {
        let trimmed = entry.trim_end_matches('/');
        if trimmed.is_empty() {
            entry.to_string()
        } else {
            trimmed.to_string()
        }
    }
}

/// Parse a boolean flag string (yes/no, true/false, 1/0)
pub fn parse_bool_flag(s: &str) -> Result<bool> {
    match s.to_lowercase().as_str() {
        "yes" | "true" | "1" => Ok(true),
        "no" | "false" | "0" => Ok(false),
        _ => Err(anyhow::anyhow!(
            "Invalid boolean value: '{}'. Expected yes/no, true/false, or 1/0",
            s
        )),
    }
}

/// Derive the FUSE mount point from an AgentHarborFS daemon socket path.
///
/// When `AH_DEV_MODE` is not set in the current process but the daemon was started
/// with worktree isolation, `get_default_mount_point()` returns the non-isolated
/// path (e.g. `/run/user/1018/agentharborfs`). This function extracts the worktree suffix
/// directly from the socket path to find the correct mount point.
///
/// Socket path structure (with worktree isolation):
///   `{runtime_dir}/agentharborfsd/{worktree_suffix}/{socket_name}`
///   → mount: `{runtime_dir}/agentharborfs-{worktree_suffix}`
///
/// Socket path structure (without isolation):
///   `{runtime_dir}/agentharborfsd/{socket_name}`
///   → mount: `{runtime_dir}/agentharborfs`
#[cfg(target_os = "linux")]
fn derive_mount_point_from_socket(socket: &Path) -> Option<std::path::PathBuf> {
    // socket  = /run/user/1018/agentharborfsd/agent-harbor-4-c8b5deda/ah-fs-snapshots-daemon
    // parent  = /run/user/1018/agentharborfsd/agent-harbor-4-c8b5deda
    let parent = socket.parent()?;
    let parent_name = parent.file_name()?.to_str()?;

    // grandparent = /run/user/1018/agentharborfsd
    let grandparent = parent.parent()?;
    let gp_name = grandparent.file_name()?.to_str()?;

    if gp_name == "agentharborfsd" {
        // Worktree-isolated: the intermediate directory is the suffix.
        // runtime_dir = /run/user/1018
        let runtime_dir = grandparent.parent()?;
        Some(runtime_dir.join(format!("agentharborfs-{}", parent_name)))
    } else if parent_name == "agentharborfsd" {
        // No worktree suffix — socket is directly in agentharborfsd/.
        let runtime_dir = parent.parent()?;
        Some(runtime_dir.join("agentharborfs"))
    } else {
        None
    }
}

/// Normalize an AgentHarborFS control endpoint path for the current platform.
fn normalize_agentharborfs_control_endpoint(workspace_path: &Path, endpoint: &Path) -> PathBuf {
    #[cfg(target_os = "linux")]
    {
        // First check if the workspace itself has a control file (workspace inside FUSE mount)
        let workspace_control = workspace_path.join(".agentharborfs/control");
        if workspace_control.exists() {
            return workspace_control;
        }

        // Walk up from workspace_path to find the FUSE mount root. This handles the common
        // case where the workspace is a subdirectory of the mount (e.g., workspace at
        // /run/user/1003/agentharborfs-xxx/my-project while control is at
        // /run/user/1003/agentharborfs-xxx/.agentharborfs/control). This is more robust than relying
        // on environment variables (AH_DEV_MODE) which may not be set in subprocesses.
        if let Some(mount_root) = find_agentharborfs_mount_root(workspace_path) {
            let control = mount_root.join(".agentharborfs").join("control");
            tracing::debug!(
                target: "ah::sandbox::agentharborfs",
                control = %control.display(),
                "Found AgentHarborFS control file by walking up from workspace"
            );
            return control;
        }

        // Use DaemonPaths to get the correct FUSE mount point (respects AH_DEV_MODE for
        // worktree isolation). This is more robust than parsing the socket path structure.
        let mount_point = ah_domain_types::get_default_mount_point();
        let fuse_control = mount_point.join(".agentharborfs/control");

        tracing::debug!(
            target: "ah::sandbox::agentharborfs",
            endpoint = %endpoint.display(),
            mount_point = %mount_point.display(),
            fuse_control = %fuse_control.display(),
            "Normalizing AgentHarborFS control endpoint"
        );

        if fuse_control.exists() {
            return fuse_control;
        }

        // Fallback: derive mount point from socket endpoint structure.
        //
        // When AH_DEV_MODE is not set in the current process (e.g. the `ah` binary
        // was invoked by a test script that didn't propagate the env var), but the
        // daemon was started with worktree isolation, get_default_mount_point()
        // returns the non-isolated path. We can still find the correct mount by
        // extracting the worktree suffix embedded in the socket path.
        if let Some(derived_mount) = derive_mount_point_from_socket(endpoint) {
            let derived_control = derived_mount.join(".agentharborfs/control");
            tracing::debug!(
                target: "ah::sandbox::agentharborfs",
                derived_mount = %derived_mount.display(),
                derived_control = %derived_control.display(),
                "Trying derived mount point from socket path structure"
            );
            if derived_control.exists() {
                return derived_control;
            }
        }

        // Fallback: return endpoint as-is (may be a direct control file path)
        endpoint.to_path_buf()
    }

    #[cfg(target_os = "windows")]
    {
        let endpoint_str = endpoint.to_string_lossy();
        if endpoint_str.ends_with("\\.agentharborfs\\control")
            || endpoint_str.ends_with("/.agentharborfs/control")
        {
            return endpoint.to_path_buf();
        }

        let workspace_control = workspace_path.join(".agentharborfs").join("control");
        if workspace_control.exists() {
            return workspace_control;
        }

        let drive = endpoint_str.trim_end_matches('\\').trim_end_matches('/');
        let drive = drive.trim_end_matches(':');
        if drive.len() == 1 {
            let mut chars = drive.chars();
            if chars.next().map(|c| c.is_ascii_alphabetic()).unwrap_or(false) {
                return PathBuf::from(format!("{}:\\.agentharborfs\\control", drive));
            }
        }

        if endpoint.is_dir() {
            let candidate = endpoint.join(".agentharborfs").join("control");
            if candidate.exists() {
                return candidate;
            }
        }
        endpoint.to_path_buf()
    }

    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        let _ = workspace_path;
        endpoint.to_path_buf()
    }
}

/// Find the AgentHarborFS FUSE mount root by walking up from a path looking for `.agentharborfs/control`.
///
/// This is used for the bind-mount approach (F18) to determine the mount root when
/// configuring the AgentHarborFS overlay. The mount root is needed to validate that the
/// FUSE mount is accessible and to set up the bind mount correctly.
///
/// Returns `None` if no AgentHarborFS control file is found.
#[cfg(target_os = "linux")]
fn find_agentharborfs_mount_root(start_path: &Path) -> Option<PathBuf> {
    let mut cursor = start_path;
    loop {
        let control_path = cursor.join(".agentharborfs").join("control");
        if control_path.exists() {
            return Some(cursor.to_path_buf());
        }
        match cursor.parent() {
            Some(parent) => cursor = parent,
            None => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::disallowed_methods)] // tests use println!/eprintln! for diagnostics
    use super::*;
    use ah_fs_snapshots::{ProviderCapabilities, SnapshotInfo, SnapshotRef};
    #[cfg(target_os = "macos")]
    use ci_skip_tracker::skip_void;
    use clap::Parser;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    /// The macOS interpose sandbox pins, for its child, the snapshots-daemon
    /// socket the client and the daemon resolve ([`DaemonPaths`]), not a path
    /// of its own.
    ///
    /// Regression (issue `2026-11-04-the-macos-interpose-sandbox-defaults-the-snapshots-socket-to-a-path-no-daemon-binds`):
    /// the default was a hard-coded
    /// `$HOME/Library/Caches/agent-harbor/run/ah-fs-snapshots-daemon.sock`,
    /// which matches neither the LaunchDaemon's socket nor the dev-mode
    /// per-workspace one, so no daemon ever listened there. The rule is the
    /// same on every platform, so this runs (and was seen failing) on Linux.
    ///
    /// @tag sandbox
    /// @tag unit
    /// @spec specs/FS-Snapshots/FS-Snapshots-Overview.md
    #[test]
    fn interpose_sandbox_pins_the_snapshots_socket_daemon_paths_resolves() {
        use std::ffi::OsStr;
        let home = Some(OsStr::new("/Users/dev"));
        let resolved =
            ah_domain_types::DaemonPaths::for_current_platform().socket_path_without_override();
        assert_eq!(
            interpose_snapshots_daemon_socket_to_pin(None, home),
            Some(resolved.clone()),
            "with no AH_FS_SNAPSHOTS_DAEMON_SOCKET, the sandbox pins the socket DaemonPaths \
             resolves for this build"
        );
        // An empty value is no override for `DaemonPaths::socket_path`, so the
        // sandbox treats it the same way rather than passing it on.
        assert_eq!(
            interpose_snapshots_daemon_socket_to_pin(Some(OsStr::new("")), home),
            Some(resolved.clone()),
            "an empty AH_FS_SNAPSHOTS_DAEMON_SOCKET is no override"
        );
        // Nor is a value that is not UTF-8: `socket_path` reads the variable
        // with `std::env::var`, which rejects it.
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            assert_eq!(
                interpose_snapshots_daemon_socket_to_pin(
                    Some(OsStr::from_bytes(b"/tmp/\xff")),
                    home
                ),
                Some(resolved),
                "a non-UTF-8 AH_FS_SNAPSHOTS_DAEMON_SOCKET is no override"
            );
        }
        assert_eq!(
            interpose_snapshots_daemon_socket_to_pin(
                Some(OsStr::new("/tmp/explicit/ah-fs-snapshots-daemon")),
                home
            ),
            None,
            "an explicit AH_FS_SNAPSHOTS_DAEMON_SOCKET is kept as the caller set it"
        );
    }

    /// With `HOME` unset or empty the interpose sandbox pins no
    /// snapshots-daemon socket: the macOS dev-mode socket is under `HOME`, and
    /// resolving it without one panics, which must not abort the launch.
    ///
    /// @tag sandbox
    /// @tag unit
    /// @spec specs/FS-Snapshots/FS-Snapshots-Overview.md
    #[test]
    fn interpose_sandbox_pins_no_snapshots_socket_without_home() {
        use std::ffi::OsStr;
        for home in [None, Some(OsStr::new(""))] {
            assert_eq!(
                interpose_snapshots_daemon_socket_to_pin(None, home),
                None,
                "HOME {home:?}: nothing to resolve the dev-mode socket under"
            );
        }
    }

    /// What the delegated-scope supervisor does after forwarding a stop
    /// signal, step by step: it waits for the inner launcher's own exit for
    /// up to [`INNER_LAUNCHER_EXIT_BOUND`] (the teardown that removes the
    /// workspace runs in that time), kills the scope only when that bound
    /// passes without the exit, or when the scope outlives the exit by more
    /// than [`SCOPE_AFTER_INNER_EXIT_BOUND`] (a PID-namespace init ignoring
    /// the signal), and does nothing once the scope is inactive — whichever
    /// of the two the supervisor saw.
    ///
    /// @tag sandbox
    /// @tag unit
    /// @spec specs/Task-Resource-Management.md
    #[cfg(target_os = "linux")]
    #[test]
    fn the_supervisor_waits_for_the_inner_launcher_before_it_kills_the_scope() {
        use std::time::{Duration, Instant};

        let signalled_at = Instant::now();
        let at = |after: Duration| signalled_at + after;

        // An inactive scope ends the wait, whatever the clocks say.
        for inner_exited_at in [None, Some(at(Duration::from_secs(1)))] {
            assert_eq!(
                scope_stop_step(
                    at(Duration::from_secs(60)),
                    signalled_at,
                    inner_exited_at,
                    false
                ),
                ScopeStopStep::Inactive
            );
        }

        // The inner launcher still runs: its teardown (a `git worktree remove`
        // of a large checkout, say) is waited for up to its bound, which used
        // to be 250 ms.
        for after in [
            Duration::ZERO,
            Duration::from_millis(250),
            Duration::from_secs(5),
            INNER_LAUNCHER_EXIT_BOUND - Duration::from_millis(1),
        ] {
            assert_eq!(
                scope_stop_step(at(after), signalled_at, None, true),
                ScopeStopStep::Wait,
                "{after:?} after the signal, with the inner launcher still running"
            );
        }
        assert_eq!(
            scope_stop_step(at(INNER_LAUNCHER_EXIT_BOUND), signalled_at, None, true),
            ScopeStopStep::Kill,
            "the inner launcher's bound passed"
        );

        // The inner launcher exited: a scope still active gets the short
        // grace after that exit, counted from the exit, not from the signal.
        let exited_at = at(Duration::from_secs(3));
        assert_eq!(
            scope_stop_step(exited_at, signalled_at, Some(exited_at), true),
            ScopeStopStep::Wait
        );
        assert_eq!(
            scope_stop_step(
                exited_at + SCOPE_AFTER_INNER_EXIT_BOUND - Duration::from_millis(1),
                signalled_at,
                Some(exited_at),
                true
            ),
            ScopeStopStep::Wait
        );
        assert_eq!(
            scope_stop_step(
                exited_at + SCOPE_AFTER_INNER_EXIT_BOUND,
                signalled_at,
                Some(exited_at),
                true
            ),
            ScopeStopStep::Kill
        );
        // An exit right at the end of its bound still gets the grace.
        let late_exit = at(INNER_LAUNCHER_EXIT_BOUND - Duration::from_millis(1));
        assert_eq!(
            scope_stop_step(
                at(INNER_LAUNCHER_EXIT_BOUND),
                signalled_at,
                Some(late_exit),
                true
            ),
            ScopeStopStep::Wait
        );
    }

    /// How the Linux `--sandbox` relaunch ended reads, for the session row
    /// its launch registered, by the rule every re-run site shares
    /// (`crate::agent::launch_wait::RerunOutcome`): the relaunched command's
    /// code or signal is the wait status the launch ends by, and only a stop
    /// signal this launch was sent (and terminated the scope with) is a stop
    /// — the relaunched copy dying by a signal of its own lost its execution
    /// and is `interrupted` (NI-OD5), as the recorder reads the same death,
    /// and so does a `SIGTERM` this launch was sent (a reboot or a logout,
    /// NI-M7 (1)) and a non-zero exit nobody stopped (a crash, NI-M7 (2)).
    ///
    /// @tag inbox-prioritization
    /// @tag unit
    /// @spec specs/CLI/server.md#signals-and-exit-status
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::parallel(env)]
    fn test_a_sandbox_relaunch_reads_as_a_rerun_outcome() {
        use crate::session_priority::AdoptedRunEnd;
        use std::os::unix::process::ExitStatusExt as _;
        for (ended, signal, code, stop, end) in [
            (
                RelaunchEnded::Exited(0),
                None,
                Some(0),
                None,
                AdoptedRunEnd::Succeeded,
            ),
            // NI-M7 (2): a non-zero exit no stop explains is a crash.
            (
                RelaunchEnded::Exited(3),
                None,
                Some(3),
                None,
                AdoptedRunEnd::Interrupted,
            ),
            (
                RelaunchEnded::Signalled(libc::SIGKILL),
                Some(libc::SIGKILL),
                None,
                None,
                AdoptedRunEnd::Interrupted,
            ),
            // NI-M7 (1): a `SIGTERM` (a reboot, a logout) is a lost
            // execution; the sandbox's `SIGQUIT` and a `SIGINT` are stops.
            (
                RelaunchEnded::Stopped(libc::SIGTERM),
                Some(libc::SIGTERM),
                None,
                Some(libc::SIGTERM),
                AdoptedRunEnd::Interrupted,
            ),
            (
                RelaunchEnded::Stopped(libc::SIGQUIT),
                Some(libc::SIGQUIT),
                None,
                Some(libc::SIGQUIT),
                AdoptedRunEnd::Stopped,
            ),
        ] {
            let outcome = DelegatedRelaunchEnd {
                ended,
                handlers: Vec::new(),
            }
            .outcome();
            assert_eq!(
                (
                    outcome.status.signal(),
                    outcome.status.code(),
                    outcome.stop_signal
                ),
                (signal, code, stop),
                "{ended:?}"
            );
            assert_eq!(outcome.run_end(), end, "{ended:?}");
        }
    }

    struct FailureLog(PathBuf);

    impl Drop for FailureLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                use std::io::Write as _;

                let size = std::fs::metadata(&self.0).map(|meta| meta.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "test log: {} ({size} bytes)",
                    self.0.display()
                );
            }
        }
    }

    fn sandbox_run_args_for_test() -> SandboxRunArgs {
        SandboxRunArgs {
            deprecated_type: None,
            selection: Default::default(),
            overrides: Default::default(),
            allow_nested_sandbox: None,
            seccomp: None,
            agentharborfs_socket: None,
            branch_id: None,
            via_daemon: false,
            detach: false,
            from_snapshot: None,
            ttl: None,
            job_name: None,
            labels: Vec::new(),
            command_status_file: None,
            workload_env_file: None,
            session_id: None,
            notification_drain_org: None,
            notification_drain_database: None,
            command: vec!["true".to_string()],
        }
    }

    /// A sandbox job's workload environment file is read, removed and laid
    /// over the workload's environment, each of its variables replacing the
    /// launcher's value of the same name; a file with an invalid name, a NUL
    /// or a non-string value refuses the launch (Direct-Sandbox-Launch.md
    /// § The launcher's environment). Fails if the file stays on disk, if a
    /// launcher value survives a workload value of the same name, or if a bad
    /// file is accepted.
    ///
    /// @tag unit
    #[test]
    fn a_workload_env_file_is_taken_once_and_laid_over_the_workload_env() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("workload-env.json");
        std::fs::write(&file, r#"{"HOME":"/job/home","JOB_VAR":"v=1 x"}"#).unwrap();
        let workload = take_workload_env_file(&file).expect("a valid file");
        assert!(!file.exists(), "the file must be removed once read");
        let mut env = vec![
            ("HOME".to_string(), "/daemon/home".to_string()),
            ("PATH".to_string(), "/bin".to_string()),
        ];
        overlay_workload_env(&mut env, workload);
        env.sort();
        assert_eq!(
            env,
            [
                ("HOME".to_string(), "/job/home".to_string()),
                ("JOB_VAR".to_string(), "v=1 x".to_string()),
                ("PATH".to_string(), "/bin".to_string()),
            ]
        );

        for bad in [
            r#"{"BAD-NAME":"x"}"#,
            r#"{"":"x"}"#,
            r#"{"A":"x\u0000y"}"#,
            r#"{"A":1}"#,
            r#"["A","x"]"#,
        ] {
            assert!(
                parse_workload_env(bad.as_bytes()).is_err(),
                "accepted {bad}"
            );
        }
        assert!(
            take_workload_env_file(&dir.path().join("missing.json")).is_err(),
            "a missing file must refuse the launch"
        );
    }

    /// The `[sandbox]` settings `args` lowers to on `host`, against `config`
    /// and no environment.
    fn lowered_for_test(
        args: &SandboxRunArgs,
        config: &ah_config_types::sandbox_profiles::EffectiveConfig,
        host: SandboxHostCapacity,
    ) -> SandboxConfig {
        let resolved = resolved_for_test(args, config, host);
        SandboxRunArgs::admitted_config(&resolved).expect("lowers").settings
    }

    /// The spec `args` resolves to on `host`, against `config` and no
    /// environment.
    fn resolved_for_test(
        args: &SandboxRunArgs,
        config: &ah_config_types::sandbox_profiles::EffectiveConfig,
        host: SandboxHostCapacity,
    ) -> crate::sandbox_selection::ResolvedSandbox {
        let extra = args.extra_selections();
        crate::sandbox_selection::resolve_invocation_on(
            crate::sandbox_selection::SandboxInvocation {
                selection: &args.selection,
                overrides: &args.overrides,
                extra: &extra,
                extra_overrides: &[],
                default_profile: crate::sandbox_selection::DEFAULT_PROFILE,
            },
            config,
            &|_| None,
            host,
        )
        .expect("resolves")
    }

    /// The delegated-scope relaunch passes ah's own argv through
    /// `systemd-run`, which expands `$` from v254 on. The version gate
    /// decides whether `--expand-environment=no` is passed, so it must read
    /// the release correctly from real `--version` output.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::parallel(env)]
    fn systemd_major_version_parses_real_version_banners() {
        for (banner, expected) in [
            ("systemd 258 (258.7)\n+PAM +AUDIT", Some(258)),
            ("systemd 255 (255.4-1ubuntu8.6)\n+PAM", Some(255)),
            ("systemd 254 (254)", Some(254)),
            ("systemd 249 (249.11-0ubuntu3.12)\n+PAM", Some(249)),
            ("systemd 253~rc1 (253~rc1)", Some(253)),
            ("", None),
            ("not-systemd 300", None),
            ("systemd", None),
        ] {
            assert_eq!(
                parse_systemd_major_version(banner),
                expected,
                "banner {banner:?}"
            );
        }
    }

    /// MACSB-AREQ1 under the chroot approach of `ah sandbox` (approach 1): the
    /// launch's private temporary directory is a new `0700` directory of its
    /// own inside the launch's chroot root, named to the chrooted workload by
    /// its path inside the chroot (`/tmp/ah-launch-…`) and to a workload on
    /// the host's paths (the local launcher's fallback) by its host path; the
    /// profile grants both; two launches never share one; it leaves nothing
    /// behind. Without a chroot it is in this user's temporary root, as for
    /// `ah <agent>`. Fails if approach 1 goes back to a directory in the
    /// workspace (the `.ah-tmp-<pid>` it used before), to one a chroot cannot
    /// see, or to one that outlives the launch.
    #[cfg(target_os = "macos")]
    #[test]
    #[serial_test::parallel(env)]
    fn the_chroot_approach_gets_a_private_temporary_directory_inside_its_chroot() {
        use std::os::unix::fs::PermissionsExt as _;
        let scratch = tempfile::tempdir().expect("scratch");
        let chroot_root = scratch.path().join("sandbox-1");
        std::fs::create_dir_all(&chroot_root).expect("chroot root");
        let canonical_root = chroot_root.canonicalize().expect("canonical root");

        let first = launch_private_temp_dir(Some(&chroot_root)).expect("first");
        let second = launch_private_temp_dir(Some(&chroot_root)).expect("second");
        let host = first.dir.path().to_path_buf();
        assert_eq!(
            host.parent(),
            Some(canonical_root.join("tmp").as_path()),
            "in the chroot root's own tmp/: {}",
            host.display()
        );
        let name = host.file_name().and_then(|n| n.to_str()).expect("a name");
        assert!(
            name.starts_with(ah_core::launch_temp_dir::PRIVATE_LAUNCH_TEMP_DIR_PREFIX),
            "{name}"
        );
        assert_eq!(
            std::fs::metadata(&host).expect("metadata").permissions().mode() & 0o777,
            0o700,
            "owner-only"
        );
        let inside = PathBuf::from("/tmp").join(name);
        assert_eq!(first.inside_chroot.as_deref(), Some(inside.as_path()));
        assert_eq!(
            first.value_for(true),
            inside.to_string_lossy(),
            "a chrooted workload is told the path it sees"
        );
        assert_eq!(
            first.value_for(false),
            host.to_string_lossy(),
            "a workload on the host's paths is told the host path"
        );
        assert_eq!(first.profile_paths(), vec![host.clone(), inside]);
        assert_ne!(
            first.dir.path(),
            second.dir.path(),
            "each launch has a directory of its own"
        );
        std::fs::write(host.join("left-behind"), "x").expect("the workload writes there");
        first.dir.remove().expect("remove the first");
        second.dir.remove().expect("remove the second");
        assert!(!host.exists(), "the directory goes away with the launch");

        let unchrooted = launch_private_temp_dir(None).expect("without a chroot");
        assert_eq!(unchrooted.inside_chroot, None);
        assert_eq!(
            unchrooted.dir.path().parent(),
            Some(
                ah_core::launch_temp_dir::user_temp_root()
                    .expect("user temp root")
                    .canonicalize()
                    .expect("canonical")
                    .as_path()
            ),
            "without a chroot, in this user's temporary root"
        );
        assert_eq!(unchrooted.value_for(true), unchrooted.value_for(false));
        unchrooted.dir.remove().expect("remove");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn default_macos_chroot_staging_dir_is_stable_for_launch_daemon() {
        assert_eq!(
            default_macos_chroot_staging_dir(),
            PathBuf::from("/tmp").join("ah-sandbox-chroot"),
            "the CLI and root LaunchDaemon must agree even when the user's TMPDIR differs"
        );
    }

    /// The macOS daemon relay recorder must stay a *relay*, and must stay
    /// buildable on every host.
    ///
    /// This test exists because `launch_via_daemon`'s recorder config was a
    /// fully-enumerated struct literal sealed behind `#[cfg(target_os =
    /// "macos")]`. When `require_confirmed_retirement` was added to
    /// `PassthroughRecorderConfig`, Linux and Windows CI stayed green and only
    /// `Build package | aarch64-darwin` failed with E0063 — a whole platform's
    /// build broken by a field nobody on the other two platforms could see.
    /// Running this on every target is the point: a future field addition now
    /// fails to compile here first.
    ///
    /// The assertions pin the semantics that make this config a relay rather
    /// than an owner, since "compiles" is not the same as "correct", and then
    /// the remaining transport-tuning values, so every field is pinned.
    #[test]
    #[serial_test::parallel(env)]
    fn external_pty_relay_config_is_a_relay_not_an_owner() {
        let socket = PathBuf::from("/tmp/ah-sandbox-session-relay.sock");
        let output_buffer = Arc::new(Mutex::new(Vec::new()));
        let config = external_pty_relay_recorder_config(&socket, 120, 40, &output_buffer);

        // The daemon spawned the agent and holds the slave FD; this recorder
        // owns no process tree, so it must not claim to require confirmed
        // owned-tree retirement. `run_external_pty` never calls
        // `retire_capture()` — asking for confirmation it structurally cannot
        // produce would only make the follower grace period below skippable
        // on a requested shutdown.
        assert!(
            !config.require_confirmed_retirement,
            "external-PTY relay owns no process tree; confirmed retirement is unobtainable here"
        );

        // A non-zero grace period is what lets a follower attach after the
        // agent exits. It is only honoured unconditionally — even when a
        // shutdown has been requested — while `require_confirmed_retirement`
        // is false, so these two travel together.
        assert_eq!(
            config.session_socket_grace_period_ms, 5000,
            "late-joining followers need the grace window this path is built around"
        );

        // Relay, not spawner: no command, no env, no cwd, no impersonation.
        assert!(
            config.command.is_empty(),
            "the relay must not spawn a command"
        );
        assert!(config.args.is_empty(), "the relay must not spawn a command");
        assert!(
            config.env_vars.is_empty(),
            "the relay does not own the agent's environment"
        );
        assert!(
            config.cwd.is_none(),
            "the externally-managed PTY owns the agent's cwd"
        );
        assert!(
            !config.non_interactive,
            "the relay spawns nothing, so there is no launch to apply the non-interactive \
             defaults to"
        );
        assert_eq!(
            config.spawn_identity,
            ah_core::session_identity::SpawnIdentity::InheritCallerToken,
            "nothing is spawned here, so there is no identity to impersonate"
        );

        // SC17 injection belongs to the spawning path, not this one.
        assert!(
            config.mitm_proxy_listen.is_none(),
            "MITM injection belongs to the spawn path"
        );
        assert!(
            config.mitm_proxy_env.is_none(),
            "MITM injection belongs to the spawn path"
        );
        assert!(
            config.trace_shim_path.is_none(),
            "shim injection belongs to the spawn path"
        );
        assert!(
            config.link_resolver_root.is_none(),
            "link resolution belongs to the spawn path"
        );
        assert!(
            config.telemetry.is_none(),
            "a relay records no session, so it exports no session spans"
        );

        // Session-socket transport only; no `.ahr` file is produced here.
        assert!(
            config.out_file.is_none(),
            "this path records to the session socket, not a file"
        );
        assert_eq!(
            config.session_socket_path.as_deref(),
            Some(socket.as_path())
        );
        assert_eq!((config.pty_cols, config.pty_rows), (120, 40));
        assert!(
            config
                .output_buffer
                .as_ref()
                .is_some_and(|buffer| Arc::ptr_eq(buffer, &output_buffer)),
            "the caller's capture buffer must be wired up"
        );

        // Transport tuning. These carry no relay-vs-owner meaning, but the
        // helper exists to keep the macOS values identical to the literal it
        // replaced, and only `aarch64-darwin` runs this config for real — so
        // pin each one here, where every host's test run will notice a drift.
        // With the assertions above, all 21 fields are now pinned.
        assert_eq!(config.brotli_q, 4, "relay brotli quality drifted");
        assert_eq!(
            config.session_socket_max_frames, 1024,
            "relay session-socket backlog frame cap drifted"
        );
        assert_eq!(
            config.session_socket_max_bytes,
            4 * 1024 * 1024,
            "relay session-socket backlog byte cap drifted"
        );
        assert_eq!(
            config.follower_send_timeout_ms, 500,
            "relay follower send timeout drifted"
        );
        assert_eq!(
            config.output_buffer_max_bytes, None,
            "the relay's capture buffer is uncapped"
        );
    }

    /// The two Windows sandbox env-var overrides —
    /// `AGENTHARBORFS_INTERPOSE_SAFETY_NET` and
    /// `AGENTHARBORFS_INTERPOSE_PASSTHROUGH_RESPELL` — share one predicate so
    /// they cannot drift apart on which spellings count as "off".  A value
    /// this predicate mis-reads as disabled would silently switch off a
    /// defense-in-depth mechanism; one it mis-reads as enabled would ignore an
    /// operator's explicit opt-out (and, for the respell, quietly invalidate an
    /// ablation measurement).
    #[cfg(target_os = "windows")]
    #[test]
    #[serial_test::parallel(env)]
    fn env_value_is_disabled_accepts_exactly_the_documented_off_spellings() {
        for off in [
            "0", "false", "off", "no", "disabled", "FALSE", " Off ", "DISABLED",
        ] {
            assert!(
                env_value_is_disabled(&Some(off.to_string())),
                "`{off}` is a documented off-value"
            );
        }
        for on in ["1", "true", "yes", "on", "enabled", "", "  ", "2", "maybe"] {
            assert!(
                !env_value_is_disabled(&Some(on.to_string())),
                "`{on}` must not be read as an opt-out"
            );
        }
        // Absent is NOT disabled — each caller owns its own default. The safety
        // net defaults ON (absent → enabled); the pass-through respell defaults
        // OFF by additionally requiring `is_some()` at its call site, so this
        // predicate must NOT report `None` as disabled or the two callers could
        // not have opposite defaults from one helper.
        assert!(!env_value_is_disabled(&None));
    }

    /// Every drive the § 5.8 map redirects gets a target that passes through
    /// to THAT drive: the workspace's drive the branch root, every other
    /// drive a policy root is on the branch's view of it
    /// (`<mount>\branches\<id>@<L>`). Until 2026-10-03 every drive got the
    /// branch root, whose passthrough goes to the workspace's drive, and a
    /// session with roots on two drives could not start a process
    /// (`e2e_windows_sandbox_roots_on_two_drives_run_like_one`).
    #[cfg(target_os = "windows")]
    #[test]
    #[serial_test::parallel(env)]
    fn every_redirected_drive_is_pointed_at_a_view_of_itself() {
        let mount = Path::new(r"C:\Users\u\AppData\Local\AgentHarbor\agentharborfs");
        let id = "00000000000000ab";
        let branch_root = mount.join("branches").join(id);
        let exec = branch_root.join("ah").join("ws");
        let plan = build_winfsp_overlay_device_map(
            Path::new(r"D:\ah\ws"),
            &exec,
            "agentharborfs:fuse:00000000000000ab:C:\\mount",
            &[
                PathBuf::from(r"C:\carve"),
                PathBuf::from(r"c:\blacklisted"),
                PathBuf::from(r"D:\elsewhere-on-the-workspace-drive"),
                PathBuf::from(r"E:\overlay"),
            ],
        )
        .expect("plan for a drive-letter workspace");
        let targets: Vec<(String, String)> = plan
            .drives
            .iter()
            .map(|d| (d.drive.clone(), d.overlay_target.clone()))
            .collect();
        let target_of = |p: PathBuf| ah_sandbox_windows::nt_device_target_for_win32_path(&p);
        assert_eq!(
            targets,
            vec![
                ("D:".to_string(), target_of(branch_root.clone())),
                (
                    "C:".to_string(),
                    target_of(mount.join("branches").join(format!("{id}@C")))
                ),
                (
                    "E:".to_string(),
                    target_of(mount.join("branches").join(format!("{id}@E")))
                ),
            ],
            "one redirect per drive, each to a view of that drive"
        );
        assert!(targets[1].1.ends_with(r"\branches\00000000000000ab@C"));
        assert!(targets[0].1.ends_with(r"\branches\00000000000000ab"));

        // A branch root that is not `<mount>\branches\<id>` has no view of a
        // second drive to offer, and no map is better than a wrong one.
        assert!(
            build_winfsp_overlay_device_map(
                Path::new(r"D:\ah\ws"),
                &mount.join("elsewhere").join(id).join("ah").join("ws"),
                "token",
                &[PathBuf::from(r"C:\carve")],
            )
            .is_none()
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    #[serial_test::parallel(env)]
    fn interpose_safety_net_sanitizes_cleanup_token_with_path_separators() {
        // `cleanup_token` from ah-fs-snapshots agentharborfs paths on Windows commonly
        // contains `:` and `\` (e.g. `agentharborfs:fuse:branch-xyz:D:\Users\...`).
        // The safety-net session_id must reject those characters — see
        // ah_sandbox_windows::device_map_per_process::sandbox_device_map_directory.
        // Regression coverage for the bench-nim-bootstrap sandbox-agentharborfs-interpose
        // path that failed with "session_id must not contain path separators
        // or NUL bytes".
        let raw = r"agentharborfs:fuse:branch-abc:D:\Users\zahary\AppData\Local\workdir";
        let plan = build_interpose_safety_net(Path::new(r"D:\ah\dev\agent-harbor"), raw)
            .expect("safety-net plan must be built for a drive-letter workspace");
        assert!(
            !plan.session_id.contains('\\')
                && !plan.session_id.contains('/')
                && !plan.session_id.contains('\0'),
            "session_id must not contain path separators or NUL bytes, got {:?}",
            plan.session_id
        );
        // Sanitized token round-trips through the device-map validator that
        // gates the actual Windows syscall.
        let _ = ah_sandbox_windows::device_map_per_process::sandbox_device_map_directory(
            &plan.session_id,
        )
        .expect("session_id must satisfy sandbox_device_map_directory");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn agentharborfs_interpose_shim_lookup_accepts_package_lib_dir() {
        let tmp = tempfile::tempdir().expect("temp package root");
        let lib = tmp.path().join("lib");
        std::fs::create_dir_all(&lib).expect("create package lib dir");
        let (prefix, suffix) = shim_library_parts("agentharborfs_interpose_shim");
        let shim = lib.join(format!("{prefix}{suffix}"));
        std::fs::write(&shim, b"shim").expect("write fake shim");

        assert_eq!(
            find_shim_library_in_dir(&lib, "agentharborfs_interpose_shim").as_deref(),
            Some(shim.as_path()),
            "AgentHarborFS interpose lookup must find production package /usr/local/lib and Nix $out/lib layouts"
        );
    }

    /// The sandbox interpose shim (which carries the network policy) must
    /// resolve through the same package layout as the AgentHarborFS shim, and must
    /// NOT be confused with it — they are separate DLLs with disjoint hooks.
    #[test]
    #[serial_test::parallel(env)]
    fn sandbox_interpose_shim_lookup_is_distinct_from_agentharborfs_shim() {
        let tmp = tempfile::tempdir().expect("temp package root");
        let lib = tmp.path().join("lib");
        std::fs::create_dir_all(&lib).expect("create package lib dir");

        let (sandbox_prefix, suffix) = shim_library_parts("ah_sandbox_interpose_shim");
        let sandbox_shim = lib.join(format!("{sandbox_prefix}{suffix}"));
        std::fs::write(&sandbox_shim, b"sandbox shim").expect("write fake sandbox shim");

        let (agentharborfs_prefix, _) = shim_library_parts("agentharborfs_interpose_shim");
        let agentharborfs_shim = lib.join(format!("{agentharborfs_prefix}{suffix}"));
        std::fs::write(&agentharborfs_shim, b"agentharborfs shim")
            .expect("write fake agentharborfs shim");

        assert_eq!(
            find_shim_library_in_dir(&lib, "ah_sandbox_interpose_shim").as_deref(),
            Some(sandbox_shim.as_path()),
            "sandbox interpose lookup must return the sandbox shim"
        );
        assert_eq!(
            find_shim_library_in_dir(&lib, "agentharborfs_interpose_shim").as_deref(),
            Some(agentharborfs_shim.as_path()),
            "AgentHarborFS interpose lookup must not be captured by the sandbox shim"
        );
    }

    /// Regression (agent-harbor-pm `issues/2026-10-12-the-backstore-lifecycle-
    /// tests-sandboxed-cmd-cannot-find-ping-under-nextest.md`): a parent whose
    /// variable is spelled `Path` — the Windows default outside MSYS — must
    /// not hand the child a second, `PATH=<ah dir>`-only entry.
    #[test]
    #[serial_test::parallel(env)]
    fn windows_path_prepend_updates_the_parents_own_spelling_once() {
        let mut env_vars = vec![
            (
                "ComSpec".to_string(),
                r"C:\WINDOWS\system32\cmd.exe".to_string(),
            ),
            (
                "Path".to_string(),
                r"C:\WINDOWS\system32;C:\WINDOWS".to_string(),
            ),
            ("TEMP".to_string(), r"C:\t".to_string()),
        ];
        prepend_to_path_env_var(&mut env_vars, r"C:\ah\bin", true);
        let path_entries: Vec<&(String, String)> =
            env_vars.iter().filter(|(name, _)| name.eq_ignore_ascii_case("PATH")).collect();
        assert_eq!(
            path_entries,
            vec![&(
                "Path".to_string(),
                r"C:\ah\bin;C:\WINDOWS\system32;C:\WINDOWS".to_string()
            )],
            "exactly one PATH variable, under the parent's spelling, carrying the host entries"
        );
        assert_eq!(
            env_vars.len(),
            3,
            "unrelated variables are kept: {env_vars:?}"
        );
    }

    /// Regression (same issue): when the `ah` directory is already on `PATH`
    /// (as under nextest, which puts the target dir there, in a different
    /// spelling), the sandbox must not lengthen `PATH` with a duplicate — it
    /// moves the entry to the front instead.
    #[test]
    #[serial_test::parallel(env)]
    fn windows_path_prepend_moves_an_existing_entry_instead_of_duplicating_it() {
        let host = r"C:/ah-targets/t\debug\deps;C:/ah-targets/t\debug\;C:\WINDOWS\system32";
        let mut env_vars = vec![("PATH".to_string(), host.to_string())];
        prepend_to_path_env_var(&mut env_vars, r"C:\AH-TARGETS\t\debug", true);
        assert_eq!(
            env_vars,
            vec![(
                "PATH".to_string(),
                r"C:\AH-TARGETS\t\debug;C:/ah-targets/t\debug\deps;C:\WINDOWS\system32".to_string()
            )]
        );
        assert!(
            env_vars[0].1.len() <= host.len(),
            "the child's PATH must not be longer than the host's when the entry was present"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn path_prepend_keeps_unix_semantics() {
        // Case matters on Unix, an empty entry (current directory) is kept,
        // and a `Path` variable is a different variable.
        let mut env_vars = vec![
            ("Path".to_string(), "/unrelated".to_string()),
            (
                "PATH".to_string(),
                "/opt/AH/bin:/usr/bin::/opt/ah/bin/".to_string(),
            ),
        ];
        prepend_to_path_env_var(&mut env_vars, "/opt/ah/bin", false);
        assert_eq!(
            env_vars,
            vec![
                ("Path".to_string(), "/unrelated".to_string()),
                (
                    "PATH".to_string(),
                    "/opt/ah/bin:/opt/AH/bin:/usr/bin:".to_string()
                ),
            ]
        );
        let mut empty = Vec::new();
        prepend_to_path_env_var(&mut empty, "/opt/ah/bin", false);
        assert_eq!(empty, vec![("PATH".to_string(), "/opt/ah/bin".to_string())]);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn windows_path_entry_identity_keeps_drive_roots_distinct_from_drive_relative() {
        assert_eq!(path_list_entry_key(r"C:\", true), r"c:\");
        assert_ne!(
            path_list_entry_key(r"C:\", true),
            path_list_entry_key("C:", true)
        );
        assert_eq!(
            path_list_entry_key(r"C:/Windows/System32/", true),
            path_list_entry_key(r"c:\windows\system32", true)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn child_pwd_tracks_sandbox_working_dir() {
        let mut env_vars = vec![
            ("PATH".to_string(), "/bin".to_string()),
            ("PWD".to_string(), "/outer/repo".to_string()),
        ];
        let sandbox_working_dir = Path::new("/tmp/ah-workspace");

        set_child_pwd_to_working_dir(&mut env_vars, sandbox_working_dir);

        let pwd_values: Vec<&str> = env_vars
            .iter()
            .filter_map(|(key, value)| (key == "PWD").then_some(value.as_str()))
            .collect();
        assert_eq!(pwd_values, vec!["/tmp/ah-workspace"]);
        assert!(
            env_vars.iter().any(|(key, value)| key == "PATH" && value == "/bin"),
            "updating PWD must preserve unrelated environment entries"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn sandbox_run_defaults_enable_containers_and_leave_kvm_off() {
        let args = sandbox_run_args_for_test();
        let effective = lowered_for_test(&args, &Default::default(), SandboxHostCapacity::UNKNOWN);

        assert!(
            effective.effective_containers(),
            "CLI sandbox defaults should allow nested containers"
        );
        assert!(
            effective.effective_vm(),
            "CLI sandbox defaults should allow VM workloads"
        );
        // `allow-kvm` defaults to false (`specs/Configuration.md` § Sandbox
        // configuration): /dev/kvm is exposed only when asked for, whatever
        // the host has.
        assert_eq!(effective.allow_kvm, Some(false));
        effective.validate().expect("default sandbox CLI config should validate");
    }

    /// The admission refusal `args` gets from `ah sandbox`
    /// (`sandbox_field_not_enforced`), which must name `field`.
    #[cfg(target_os = "linux")]
    fn assert_refused_naming(args: &SandboxRunArgs, field: &str) {
        let resolved = resolved_for_test(args, &Default::default(), SandboxHostCapacity::UNKNOWN);
        let refused = SandboxRunArgs::admitted_config(&resolved)
            .expect_err("a value no Linux local launcher enforces is refused");
        assert_eq!(
            refused.ids(),
            vec![crate::sandbox_selection::NOT_ENFORCED_ID]
        );
        assert!(
            refused.to_string().contains(&format!("`{field}`")),
            "{refused}"
        );
    }

    /// Explicit `--allow-containers`, `--allow-vms` and `--allow-kvm` values
    /// reach the lowered settings in place of the profile's defaults
    /// (`--allow-kvm yes` against its default off). On Linux `local`,
    /// `--allow-containers no` and `--allow-vms no` are refused before they
    /// are lowered, since no launcher enforces them (SBP-M4), so there each
    /// is checked to be refused naming its field; elsewhere they are lowered
    /// as given.
    #[test]
    #[serial_test::parallel(env)]
    fn sandbox_run_explicit_container_and_kvm_overrides_are_preserved() {
        let mut args = sandbox_run_args_for_test();
        args.overrides.allow_containers = Some(true);
        args.overrides.allow_vms = Some(true);
        args.overrides.allow_kvm = Some(true);

        let effective = lowered_for_test(&args, &Default::default(), SandboxHostCapacity::UNKNOWN);

        assert_eq!(effective.containers, Some(true));
        assert_eq!(effective.vm, Some(true));
        assert_eq!(effective.allow_kvm, Some(true));
        effective.validate().expect("explicit nesting overrides should validate");

        #[cfg(target_os = "linux")]
        {
            // Enforced on Linux `local` (namespace creation denied, SBP-M4):
            // admitted and lowered as given.
            let mut args = sandbox_run_args_for_test();
            args.overrides.allow_containers = Some(false);
            let effective =
                lowered_for_test(&args, &Default::default(), SandboxHostCapacity::UNKNOWN);
            assert_eq!(effective.containers, Some(false));
            effective.validate().expect("explicit containers disable should validate");
            let mut args = sandbox_run_args_for_test();
            args.overrides.allow_vms = Some(false);
            assert_refused_naming(&args, "nesting.vms");
        }
        #[cfg(not(target_os = "linux"))]
        {
            let mut args = sandbox_run_args_for_test();
            args.overrides.allow_containers = Some(false);
            args.overrides.allow_vms = Some(false);
            args.overrides.allow_kvm = Some(false);

            let effective =
                lowered_for_test(&args, &Default::default(), SandboxHostCapacity::UNKNOWN);

            assert_eq!(effective.containers, Some(false));
            assert_eq!(effective.vm, Some(false));
            assert_eq!(effective.allow_kvm, Some(false));
            effective.validate().expect("explicit VM disable should validate");
        }
    }

    /// `--allow-kvm yes` implies VM workloads even under `--allow-vms no`.
    /// On Linux `local`, `--allow-vms no` is refused before it is lowered
    /// (no launcher reads it, SBP-M4), so there the pair is checked to be
    /// refused naming `nesting.vms`; the implication itself is checked on
    /// the lowering by `sandbox_selection`'s
    /// `kvm_implies_vms_in_the_lowered_settings`.
    #[test]
    #[serial_test::parallel(env)]
    fn sandbox_run_allow_kvm_implies_allow_vms() {
        let mut args = sandbox_run_args_for_test();
        args.overrides.allow_vms = Some(false);
        args.overrides.allow_kvm = Some(true);

        #[cfg(target_os = "linux")]
        assert_refused_naming(&args, "nesting.vms");
        #[cfg(not(target_os = "linux"))]
        {
            let effective =
                lowered_for_test(&args, &Default::default(), SandboxHostCapacity::UNKNOWN);

            assert_eq!(
                effective.vm,
                Some(true),
                "--allow-kvm yes should imply VM workloads are allowed"
            );
            assert_eq!(effective.allow_kvm, Some(true));
            effective.validate().expect("kvm with implied vm validates");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn sandbox_run_clap_accepts_documented_allow_vms_flag() {
        #[derive(clap::Parser)]
        struct Wrapper {
            #[command(flatten)]
            args: SandboxRunArgs,
        }

        let wrapper = Wrapper::parse_from(["cmd", "--allow-vms", "no", "--", "true"]);

        assert_eq!(wrapper.args.overrides.allow_vms, Some(false));
        assert_eq!(wrapper.args.command, vec!["true".to_string()]);
    }

    #[derive(Clone)]
    struct RecordingProvider {
        events: Arc<Mutex<Vec<&'static str>>>,
    }

    impl Drop for RecordingProvider {
        fn drop(&mut self) {
            self.events.lock().unwrap().push("drop");
        }
    }

    impl FsSnapshotProvider for RecordingProvider {
        fn kind(&self) -> SnapshotProviderKind {
            SnapshotProviderKind::AgentHarborFs
        }

        fn detect_capabilities(&self, _repo: &Path) -> ProviderCapabilities {
            ProviderCapabilities {
                kind: SnapshotProviderKind::AgentHarborFs,
                score: 100,
                supports_cow_overlay: true,
                notes: Vec::new(),
                metadata: HashMap::new(),
            }
        }

        fn prepare_writable_workspace(
            &self,
            repo: &Path,
            mode: WorkingCopyMode,
        ) -> ah_fs_snapshots::Result<PreparedWorkspace> {
            Ok(PreparedWorkspace {
                exec_path: repo.to_path_buf(),
                working_copy: mode,
                provider: SnapshotProviderKind::AgentHarborFs,
                cleanup_token: "recording-token".to_string(),
            })
        }

        fn snapshot_now(
            &self,
            _ws: &PreparedWorkspace,
            _label: Option<&str>,
        ) -> ah_fs_snapshots::Result<SnapshotRef> {
            unimplemented!("not needed by sandbox lifetime regression test")
        }

        fn mount_readonly(&self, _snap: &SnapshotRef) -> ah_fs_snapshots::Result<PathBuf> {
            unimplemented!("not needed by sandbox lifetime regression test")
        }

        fn branch_from_snapshot(
            &self,
            _snap: &SnapshotRef,
            _mode: WorkingCopyMode,
        ) -> ah_fs_snapshots::Result<PreparedWorkspace> {
            unimplemented!("not needed by sandbox lifetime regression test")
        }

        fn list_snapshots(&self, _directory: &Path) -> ah_fs_snapshots::Result<Vec<SnapshotInfo>> {
            unimplemented!("not needed by sandbox lifetime regression test")
        }

        fn cleanup(&self, token: &str) -> ah_fs_snapshots::Result<()> {
            assert_eq!(token, "recording-token");
            self.events.lock().unwrap().push("cleanup");
            Ok(())
        }
    }

    /// `error = %err` on an [`anyhow::Error`] renders ONLY the outermost
    /// `.context()` layer, so the root cause never reaches the log. That is the
    /// defect [`ErrorChain`] exists to close, and this pins BOTH directions:
    /// the plain form must still be missing the cause (otherwise this test
    /// would pass for the wrong reason and prove nothing), and the wrapped form
    /// must contain every layer, innermost included.
    ///
    /// Ablation: change `ErrorChain`'s `write!(f, "{:#}", …)` back to `"{}"` and
    /// the `wrapped.contains(...)` assertions below fail immediately.
    #[test]
    #[serial_test::parallel(env)]
    fn error_chain_renders_every_cause_that_plain_display_drops() {
        let log = std::env::temp_dir().join(format!(
            "ah-sandbox-error-chain-{}-{}.log",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let _failure_log = FailureLog(log.clone());

        // A faithful stand-in for the real failure: an OS error at the bottom,
        // two `.context()` layers above it, exactly like the WinFsp host-spawn
        // path that logged `spawning <exe>` and nothing else.
        let root = std::io::Error::new(std::io::ErrorKind::NotFound, "The system cannot find X");
        let chained = anyhow::Error::new(root)
            .context("spawning agentharborfs-winfsp-host.exe")
            .context("preparing AgentHarborFS interpose workspace");

        let plain = format!("{chained}");
        let wrapped = format!("{}", ErrorChain(&chained));
        std::fs::write(
            &log,
            format!("ErrorChain cause-chain fidelity\nplain={plain}\nwrapped={wrapped}\n"),
        )
        .expect("create sandbox test log");

        // The defect, pinned: plain Display shows the outermost layer only.
        assert_eq!(
            plain,
            "preparing AgentHarborFS interpose workspace",
            "plain Display must still be the outermost context only, or this \
             test is not exercising the defect; log={}",
            log.display()
        );
        assert!(
            !plain.contains("The system cannot find X"),
            "plain Display must NOT contain the root cause, or this test is \
             not exercising the defect; log={}",
            log.display()
        );

        // The fix: every layer, root cause included, on one line.
        for expected in [
            "preparing AgentHarborFS interpose workspace",
            "spawning agentharborfs-winfsp-host.exe",
            "The system cannot find X",
        ] {
            assert!(
                wrapped.contains(expected),
                "ErrorChain must render `{expected}`; got {wrapped:?}; log={}",
                log.display()
            );
        }
        assert!(
            !wrapped.contains('\n'),
            "the `error` field must stay single-line for structured logs; got \
             {wrapped:?}; log={}",
            log.display()
        );

        // A leaf error must render identically through the wrapper, so applying
        // it uniformly cannot change any non-`anyhow` site's output.
        let leaf = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "Access is denied");
        assert_eq!(
            format!("{}", ErrorChain(&leaf)),
            format!("{leaf}"),
            "wrapping a leaf error must be a no-op; log={}",
            log.display()
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn prepared_sandbox_workspace_keeps_provider_alive_until_cleanup() {
        let log = std::env::temp_dir().join(format!(
            "ah-sandbox-provider-lifetime-{}-{}.log",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::write(&log, "sandbox provider ownership lifetime\n")
            .expect("create sandbox test log");
        let _failure_log = FailureLog(log.clone());
        let events = Arc::new(Mutex::new(Vec::new()));
        let provider = RecordingProvider {
            events: Arc::clone(&events),
        };
        let mut prepared = SandboxPreparedWorkspace::with_provider(
            PreparedWorkspace {
                exec_path: PathBuf::from("/tmp/agentharborfs-fskit/mount/branches/test"),
                working_copy: WorkingCopyMode::CowOverlay,
                provider: SnapshotProviderKind::AgentHarborFs,
                cleanup_token: "recording-token".to_string(),
            },
            provider,
        );

        let command_workdir = prepared.exec_path.clone();
        assert_eq!(
            command_workdir,
            PathBuf::from("/tmp/agentharborfs-fskit/mount/branches/test")
        );
        assert!(
            events.lock().unwrap().is_empty(),
            "provider must remain alive while the command workdir is still being used"
        );

        prepared
            .cleanup(Path::new("/source/repo"))
            .await
            .expect("cleanup recording workspace");
        let actual = events.lock().unwrap().clone();
        std::fs::OpenOptions::new()
            .append(true)
            .open(&log)
            .and_then(|mut file| {
                use std::io::Write as _;
                writeln!(file, "events={actual:?}")
            })
            .expect("append sandbox test log");
        assert_eq!(actual, ["cleanup", "drop"], "log={}", log.display());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn sandbox_completion_reports_retryable_workspace_cleanup_failure() {
        let log = std::env::temp_dir().join(format!(
            "ah-sandbox-cleanup-composition-{}-{}.log",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let _failure_log = FailureLog(log.clone());
        let combined = combine_sandbox_execution_and_workspace_cleanup::<()>(
            Err(anyhow::anyhow!("sandbox command failed")),
            Err(anyhow::anyhow!("ZFS absence not confirmed")),
        )
        .expect_err("both failures must remain visible");
        let cleanup_only = combine_sandbox_execution_and_workspace_cleanup(
            Ok(()),
            Err(anyhow::anyhow!("cleanup failed")),
        )
        .expect_err("successful command must not hide cleanup failure");
        std::fs::write(
            &log,
            format!("combined={combined:#}\ncleanup_only={cleanup_only:#}\n"),
        )
        .expect("write sandbox cleanup log");

        let rendered = format!("{combined:#}");
        assert!(rendered.contains("sandbox command failed"));
        assert!(rendered.contains("workspace cleanup remains retryable"));
        assert!(rendered.contains("ZFS absence not confirmed"));
        assert!(cleanup_only.to_string().contains("cleanup failed"));
    }

    /// Tests parse_bool_flag handles yes/no, true/false, 1/0 values.
    /// `--mount-rw` paths persist to the host
    /// (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` §5.4.1). The sandbox
    /// self-binds them before it binds a snapshot over the whole dataset, so
    /// the planner must know them: beside the repository they are carried
    /// across the bind, and one that contains the repository keeps the bind
    /// narrow. Before, their writes went into the snapshot and were lost.
    ///
    /// @tag ah-cli
    /// @tag unit
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::parallel(env)]
    fn sandbox_rw_paths_are_handed_to_the_view_planner() {
        use crate::branch_context::MountEntry;
        let mount = |point: &str, source: &str| MountEntry {
            mount_point: PathBuf::from(point),
            root: PathBuf::from("/"),
            fs_type: "zfs".to_string(),
            source: source.to_string(),
        };
        let mounts = vec![
            mount("/", "rpool/root"),
            mount("/home", "rpool/home"),
            mount("/tmp/ah-zfs-clones/c", "rpool/home-ah_branch"),
        ];
        let exec = Path::new("/tmp/ah-zfs-clones/c/u/repo");
        let source = Path::new("/home/u/repo");
        let config = |rw: &[&str]| SandboxConfig {
            rw_paths: rw.iter().map(|p| p.to_string()).collect(),
            ..SandboxConfig::default()
        };

        let binding =
            plan_sandbox_view_binding(exec, source, &mounts, &[], &config(&["/home/u/.cargo"]))
                .expect("plan");
        assert_eq!(binding.bind_target, Path::new("/home"));
        assert_eq!(
            binding.carried_host_paths,
            vec![PathBuf::from("/home/u/.cargo")],
            "a writable path beside the repository keeps its host content"
        );

        let binding = plan_sandbox_view_binding(exec, source, &mounts, &[], &config(&["/home/u"]))
            .expect("plan");
        assert_eq!(
            (binding.bind_source.as_path(), binding.bind_target.as_path()),
            (exec, source),
            "a writable path containing the repository keeps the bind narrow"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_bool_flag() {
        assert!(parse_bool_flag("yes").unwrap());
        assert!(parse_bool_flag("true").unwrap());
        assert!(parse_bool_flag("1").unwrap());
        assert!(!parse_bool_flag("no").unwrap());
        assert!(!parse_bool_flag("false").unwrap());
        assert!(!parse_bool_flag("0").unwrap());
        assert!(parse_bool_flag("invalid").is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::parallel(env)]
    fn cgroup_limit_translation_is_exact_and_disables_swap() {
        let log = std::env::temp_dir().join(format!(
            "ah-cgroup-limit-translation-{}-{}.log",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let _failure_log = FailureLog(log.clone());
        let limits = ah_config_types::sandbox::SandboxLimits {
            pids_max: Some(37),
            memory_high: Some("96M".to_string()),
            memory_max: Some("1g".to_string()),
            cpu_max: Some("25000 100000".to_string()),
            io_max: None,
        };
        let config = cgroup_config_for_limits(PathBuf::from("/delegated"), &limits)
            .expect("translate validated sandbox limits");
        std::fs::write(&log, format!("config={config:?}\n")).expect("write cgroup test log");

        assert_eq!(config.cgroup_root, Path::new("/delegated"));
        assert_eq!(config.pids.max, Some(37));
        assert_eq!(config.memory.high, Some(96 * 1024 * 1024));
        assert_eq!(config.memory.max, Some(1024 * 1024 * 1024));
        assert_eq!(config.memory.swap_max, Some(0));
        assert_eq!(config.cpu.max.as_deref(), Some("25000 100000"));
    }

    /// The incident host (24 CPUs, 128 GiB): what the local CLI launch paths
    /// hand sandbox-core when nothing sets a limit.
    #[cfg(target_os = "linux")]
    fn incident_host() -> SandboxHostCapacity {
        SandboxHostCapacity {
            available_cpus: Some(24),
            physical_memory_bytes: Some(128 << 30),
        }
    }

    /// `ah agent start` (and `ah claude` / `ah codex`, which launch through it)
    /// gives its sandbox host-relative limits: no CPU quota — before the fix
    /// every agent sandbox got `cpu.max = 80000 100000`, 80% of one core — and
    /// 80% of host memory, 256 PIDs per CPU, and a `/tmp` of half the memory
    /// budget instead of 256 MiB.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::parallel(env)]
    fn agent_start_sandbox_gets_host_relative_resource_defaults() {
        let args = sandbox_run_args_for_test();
        let resources = lowered_for_test(&args, &Default::default(), incident_host());
        let cgroup = launch_resources(PathBuf::from("/delegated"), &resources)
            .expect("resolve agent sandbox resources");
        let tmpfs_size = resolved_tmpfs_size(&resources).expect("resolve agent sandbox /tmp");
        let memory_max = (128u64 << 30) * 8 / 10;
        assert_eq!(cgroup.cpu.max, None, "no cpu.max quota by default");
        assert_eq!(cgroup.memory.max, Some(memory_max));
        assert_eq!(cgroup.memory.high, None);
        assert_eq!(cgroup.memory.swap_max, Some(0));
        assert_eq!(cgroup.pids.max, Some(24 * 256));
        assert_eq!(tmpfs_size, (memory_max / 2).to_string());
    }

    /// Explicit values — from the configuration file or from flags — win over
    /// the host-relative defaults, on the one path both CLI launchers share.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::parallel(env)]
    fn sandbox_run_resolves_host_defaults_and_keeps_explicit_values() {
        use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef};
        use ah_config_types::sandbox_profiles::{ConfigLayerView, EffectiveConfig};
        let file = EffectiveConfig::new(vec![ConfigLayerView {
            scope: ScopeRef::new("user", ConfigScopeTier::InvokingUser),
            origin: None,
            document: serde_json::json!({"sandbox": {
                "tmpfs-size": "1g",
                "limits": {"cpu-max": "400000 100000", "pids-max": 4096},
            }}),
        }]);
        let mut args = sandbox_run_args_for_test();
        args.overrides.memory_max = Some("8g".to_string());
        let resolved = lowered_for_test(&args, &file, incident_host());
        resolved.validate().expect("resolved values validate");
        let cgroup =
            cgroup_config_for_limits(PathBuf::from("/delegated"), &resolved.effective_limits())
                .expect("translate explicit limits");
        assert_eq!(cgroup.cpu.max.as_deref(), Some("400000 100000"));
        assert_eq!(cgroup.pids.max, Some(4096));
        assert_eq!(cgroup.memory.max, Some(8 << 30));
        assert_eq!(
            resolved.tmpfs_size.as_deref(),
            Some((1u64 << 30).to_string().as_str())
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::parallel(env)]
    fn cgroup_delegation_marker_rejects_forged_paths() {
        let log = std::env::temp_dir().join(format!(
            "ah-cgroup-marker-validation-{}-{}.log",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let _failure_log = FailureLog(log.clone());
        let accepted = validate_scope_leaf("ah-sandbox-123-deadbeef.scope");
        let traversal = validate_scope_leaf("ah-sandbox-../escape.scope");
        let unrelated = validate_scope_leaf("session.scope");
        std::fs::write(
            &log,
            format!("accepted={accepted:?}\ntraversal={traversal:?}\nunrelated={unrelated:?}\n"),
        )
        .expect("write cgroup marker test log");

        assert!(accepted.is_ok());
        assert!(traversal.is_err());
        assert!(unrelated.is_err());
    }

    /// Tests session server forwards PTY resize and signal frames.
    #[cfg(target_os = "macos")]
    #[test]
    #[serial_test::parallel(env)]
    fn session_server_forwards_control_frames() {
        use ah_core::task_manager_wire::TaskManagerMessage;
        use std::os::unix::net::UnixStream;

        let server = SessionServer::start().expect("session server");
        let path = server.socket_path.clone();
        let sender = server.clone_for_send();

        let reader = std::thread::spawn(move || {
            let mut stream = UnixStream::connect(path).expect("connect session socket");
            let first = read_task_message(&mut stream).expect("first frame");
            let second = read_task_message(&mut stream).expect("second frame");
            (first, second)
        });

        sender.send(TaskManagerMessage::PtyResize((123, 45)));
        sender.send(TaskManagerMessage::Signal(libc::SIGTERM as u32));

        let (first, second) = reader.join().expect("reader thread");
        match first {
            TaskManagerMessage::PtyResize((c, r)) => {
                assert_eq!(c, 123);
                assert_eq!(r, 45);
            }
            other => panic!("unexpected first frame {:?}", other),
        }
        match second {
            TaskManagerMessage::Signal(sig) => assert_eq!(sig as i32, libc::SIGTERM),
            other => panic!("unexpected second frame {:?}", other),
        }
    }

    #[cfg(target_os = "macos")]
    mod daemon_launch {
        //! Approach 1 of `ah sandbox` on macOS: the daemon launch and its
        //! fallback to the local launcher, tested against a **stand-in
        //! daemon**.
        //!
        //! Why a stand-in: the real `ah-fs-snapshots-daemon` runs the launch
        //! as root (`chroot(2)` + `setuid(2)`), and a host without its root
        //! LaunchDaemon (every developer laptop and CI runner that is not
        //! provisioned for it) cannot run it. The stand-in speaks the real
        //! wire protocol over a real Unix socket — the SSZ `Request` /
        //! `Response` frames the client sends and decodes, and the
        //! `TaskManagerMessage` frames on the session socket — and does only
        //! what the real daemon does on the wire
        //! (`ah_fs_snapshots_daemon::server`, `handle_launch_agentharborfs_sandbox`):
        //! it answers the launch request as soon as the "workload" is
        //! started, connects to the session socket, and sends `ExitStatus`
        //! when the workload ends. Everything on the CLI side — the client,
        //! the session server, `launch_via_daemon` and the fallback decision —
        //! is the production code. The local launcher is replaced by a
        //! counter, because what is under test is whether it is invoked at
        //! all; running a real Seatbelt launch would only add a second
        //! process to tell apart from the first.
        use super::*;
        use ah_fs_snapshots_daemon::types::{MacosLaunchResult, Request, Response};
        use ssz::Encode as _;
        use std::io::{Read as _, Write as _};
        use std::os::unix::net::{UnixListener, UnixStream};
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::{Duration, Instant};

        /// What the stand-in daemon does with the one launch request it gets.
        #[derive(Clone, Copy, Debug)]
        enum StandIn {
            /// Accept, run for the duration, then report the status.
            Run(Duration, u32),
            /// Refuse before starting anything (`Response::Error`).
            Refuse,
            /// Accept, attach to the session, then leave without a status.
            Vanish,
            /// Spawn the workload but answer only after the delay — a daemon
            /// slower than the client's acceptance bound — then try to attach
            /// to the session as the real daemon would.
            AcceptLate(Duration),
        }

        fn test_log(name: &str) -> PathBuf {
            std::env::temp_dir().join(format!(
                "ah-sandbox-daemon-launch-{name}-{}-{}.log",
                std::process::id(),
                uuid::Uuid::new_v4()
            ))
        }

        /// Serve one launch request on `socket` as `behaviour` says, and
        /// return the request's session socket path and whether the
        /// stand-in could attach to it after answering.
        fn spawn_stand_in_daemon(
            socket: PathBuf,
            behaviour: StandIn,
        ) -> std::thread::JoinHandle<(String, bool)> {
            let listener = UnixListener::bind(&socket).expect("bind stand-in daemon socket");
            std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().expect("accept launch request");
                let mut length = [0_u8; 4];
                stream.read_exact(&mut length).expect("read request length");
                let mut bytes = vec![0_u8; u32::from_be_bytes(length) as usize];
                stream.read_exact(&mut bytes).expect("read request body");
                let Request::LaunchAgentHarborFsSandbox(request) =
                    Request::from_ssz_bytes(&bytes).expect("decode launch request")
                else {
                    panic!("the stand-in daemon expected a launch request");
                };
                let session = String::from_utf8(request.session_socket).expect("session path");
                let reply = match behaviour {
                    StandIn::Refuse => Response::error("refused before spawning".to_string()),
                    StandIn::Run(..) | StandIn::Vanish | StandIn::AcceptLate(_) => {
                        Response::AgentHarborFsLaunchResult(MacosLaunchResult {
                            status: 0,
                            stdout: Vec::new(),
                            stderr: Vec::new(),
                            stdio_mode: request.stdio_mode,
                        })
                    }
                };
                let reply = reply.as_ssz_bytes();
                if let StandIn::AcceptLate(delay) = behaviour {
                    // The client may have given up and closed the connection
                    // by now, so the late answer is allowed to fail.
                    std::thread::sleep(delay);
                    let _ = stream.write_all(&(reply.len() as u32).to_be_bytes());
                    let _ = stream.write_all(&reply);
                } else {
                    stream.write_all(&(reply.len() as u32).to_be_bytes()).expect("reply length");
                    stream.write_all(&reply).expect("reply body");
                }
                drop(stream);
                let mut attached = false;
                match behaviour {
                    StandIn::Refuse => {}
                    StandIn::AcceptLate(_) => {
                        // The real daemon kills its workload when this fails.
                        attached = UnixStream::connect(&session).is_ok();
                    }
                    StandIn::Vanish => {
                        drop(UnixStream::connect(&session).expect("attach to session"));
                        attached = true;
                    }
                    StandIn::Run(duration, status) => {
                        let mut relay = UnixStream::connect(&session).expect("attach to session");
                        std::thread::sleep(duration);
                        relay
                            .write_all(
                                &ah_core::task_manager_wire::TaskManagerMessage::ExitStatus(status)
                                    .to_length_prefixed_bytes(),
                            )
                            .expect("send exit status");
                        attached = true;
                    }
                }
                (session, attached)
            })
        }

        /// A launch request of the shape `build_macos_launch_request` makes,
        /// in the mode that passes no descriptors (the stand-in has no use
        /// for them).
        fn stand_in_request(session_socket: &Path) -> MacosLaunchRequest {
            MacosLaunchRequest {
                argv: vec![b"/bin/true".to_vec()],
                env: Vec::new(),
                workdir: b"/".to_vec(),
                chroot: Vec::new(),
                uid: unsafe { libc::geteuid() },
                gid: unsafe { libc::getegid() },
                allow_read: Vec::new(),
                allow_write: Vec::new(),
                allow_exec: Vec::new(),
                deny_read: Vec::new(),
                allow_unix_sockets: Vec::new(),
                allow_network: false,
                allow_file_map: false,
                mmap_exec_policy: 0,
                mmap_exec_allowlist: Vec::new(),
                harden_process: false,
                apply_seatbelt: false,
                session_socket: session_socket.to_string_lossy().into_owned().into_bytes(),
                stdio_mode: 2,
                fd_count: 0,
                apply_chroot: false,
            }
        }

        /// Run approach 1's launch against `daemon_socket` with a counting
        /// local launcher; return the result, the local launcher's
        /// invocation count and the time taken.
        async fn launch(daemon_socket: &Path) -> (Result<()>, usize, Duration) {
            launch_with_accept_bound(daemon_socket, DAEMON_LAUNCH_ACCEPT_BOUND).await
        }

        /// [`launch`] with a client whose acceptance bound is `accept_bound`
        /// instead of the production one, so a test of what happens when it
        /// expires need not wait for the production bound.
        async fn launch_with_accept_bound(
            daemon_socket: &Path,
            accept_bound: Duration,
        ) -> (Result<()>, usize, Duration) {
            let local_runs = Arc::new(AtomicUsize::new(0));
            let session_server = SessionServer::start().expect("session server");
            let request = stand_in_request(&session_server.socket_path);
            let client = DaemonClient::for_fake_daemon(daemon_socket).with_io_timeout(accept_bound);
            let counter = Arc::clone(&local_runs);
            let started = Instant::now();
            let result = run_daemon_launch_or_fall_back(
                move || launch_via_daemon(&client, request, session_server),
                move || async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                },
            )
            .await;
            (result, local_runs.load(Ordering::SeqCst), started.elapsed())
        }

        /// A daemon-run command that outlives every launch bound runs once,
        /// and its exit status is the launch's.
        ///
        /// Regression: the launch waited 5 s for the whole daemon run and
        /// fell back to the local launcher when that expired, so a command
        /// that ran longer was run a second time by the local launcher while
        /// the daemon's copy was still running.
        ///
        /// Ablation: put a `recv_timeout(DAEMON_LAUNCH_ACCEPT_BOUND)` around
        /// the daemon launch in `run_daemon_launch_or_fall_back` that maps
        /// expiry to `NotStarted`, and this fails with one local run.
        ///
        /// @tag sandbox
        /// @spec specs/Sandboxing/Local-Sandboxing-on-macOS.md
        #[tokio::test]
        #[serial_test::parallel(env)]
        async fn a_daemon_run_outliving_the_acceptance_bound_runs_once_with_its_status() {
            let log = test_log("outlives-bound");
            let _failure_log = FailureLog(log.clone());
            let run_for = DAEMON_LAUNCH_ACCEPT_BOUND + Duration::from_secs(1);
            let temp = tempfile::tempdir().expect("daemon socket dir");
            let socket = temp.path().join("daemon.sock");
            let daemon = spawn_stand_in_daemon(socket.clone(), StandIn::Run(run_for, 7));

            let (result, local_runs, elapsed) = launch(&socket).await;
            let (session, _) = daemon.join().expect("stand-in daemon");
            std::fs::write(
                &log,
                format!(
                    "session={session}\nresult={:?}\nlocal_runs={local_runs}\nelapsed={elapsed:?}\n",
                    result.as_ref().map_err(|e| format!("{e:#}"))
                ),
            )
            .expect("write test log");

            assert_eq!(
                local_runs,
                0,
                "the local launcher ran the command again; log={}",
                log.display()
            );
            let error = result.expect_err("a status of 7 is a failed launch");
            assert!(
                format!("{error:#}").contains("exited with status 7"),
                "the daemon-run workload's status was not reported: {error:#}; log={}",
                log.display()
            );
            assert_eq!(
                error
                    .downcast_ref::<SandboxCommandFailed>()
                    .map(SandboxCommandFailed::exit_code),
                Some(7),
                "`ah sandbox` would not exit with the daemon-run workload's status; log={}",
                log.display()
            );
            assert!(
                elapsed >= run_for,
                "returned before the workload ended; log={}",
                log.display()
            );
        }

        /// A daemon-run command that exits 0 is a successful launch, and the
        /// local launcher does not run.
        ///
        /// @tag sandbox
        /// @spec specs/Sandboxing/Local-Sandboxing-on-macOS.md
        #[tokio::test]
        #[serial_test::parallel(env)]
        async fn a_daemon_run_that_succeeds_is_the_launch_result() {
            let log = test_log("succeeds");
            let _failure_log = FailureLog(log.clone());
            let temp = tempfile::tempdir().expect("daemon socket dir");
            let socket = temp.path().join("daemon.sock");
            let daemon =
                spawn_stand_in_daemon(socket.clone(), StandIn::Run(Duration::from_millis(100), 0));

            let (result, local_runs, _) = launch(&socket).await;
            daemon.join().expect("stand-in daemon");
            std::fs::write(
                &log,
                format!("result={result:?}\nlocal_runs={local_runs}\n"),
            )
            .expect("write test log");

            assert_eq!(local_runs, 0, "log={}", log.display());
            assert!(result.is_ok(), "log={}", log.display());
        }

        /// A daemon that refuses the launch, or that cannot be reached,
        /// started nothing, so the local launcher runs the command — once.
        ///
        /// @tag sandbox
        /// @spec specs/Sandboxing/Local-Sandboxing-on-macOS.md
        #[tokio::test]
        #[serial_test::parallel(env)]
        async fn a_daemon_that_started_nothing_falls_back_to_the_local_launcher_once() {
            let log = test_log("falls-back");
            let _failure_log = FailureLog(log.clone());
            let temp = tempfile::tempdir().expect("daemon socket dir");

            let refusing = temp.path().join("refusing.sock");
            let daemon = spawn_stand_in_daemon(refusing.clone(), StandIn::Refuse);
            let (refused, refused_local_runs, _) = launch(&refusing).await;
            daemon.join().expect("stand-in daemon");

            let (unreachable, unreachable_local_runs, _) =
                launch(&temp.path().join("absent.sock")).await;
            std::fs::write(
                &log,
                format!(
                    "refused={refused:?} local_runs={refused_local_runs}\n\
                     unreachable={unreachable:?} local_runs={unreachable_local_runs}\n"
                ),
            )
            .expect("write test log");

            assert_eq!(
                (refused_local_runs, unreachable_local_runs),
                (1, 1),
                "log={}",
                log.display()
            );
            assert!(
                refused.is_ok() && unreachable.is_ok(),
                "log={}",
                log.display()
            );
        }

        /// A daemon that accepted the launch and then left without an exit
        /// status may have run the command: the launch fails, and the local
        /// launcher does not run it again.
        ///
        /// @tag sandbox
        /// @spec specs/Sandboxing/Local-Sandboxing-on-macOS.md
        #[tokio::test]
        #[serial_test::parallel(env)]
        async fn a_daemon_that_loses_an_accepted_launch_does_not_fall_back() {
            let log = test_log("lost");
            let _failure_log = FailureLog(log.clone());
            let temp = tempfile::tempdir().expect("daemon socket dir");
            let socket = temp.path().join("daemon.sock");
            let daemon = spawn_stand_in_daemon(socket.clone(), StandIn::Vanish);

            let (result, local_runs, _) = launch(&socket).await;
            daemon.join().expect("stand-in daemon");
            std::fs::write(
                &log,
                format!(
                    "result={:?}\nlocal_runs={local_runs}\n",
                    result.as_ref().map_err(|e| format!("{e:#}"))
                ),
            )
            .expect("write test log");

            assert_eq!(local_runs, 0, "log={}", log.display());
            let error = result.expect_err("a lost workload is a failed launch");
            assert!(
                format!("{error:#}").contains("before reporting an exit status"),
                "{error:#}; log={}",
                log.display()
            );
        }

        /// A daemon that answers only after the acceptance bound expired may
        /// already have spawned the workload: the launch fails, the local
        /// launcher does not run the command, and the daemon can no longer
        /// attach to the session (the real daemon kills its workload when it
        /// cannot), so the command runs at most once.
        ///
        /// Regression guard for the classification: a request that went out
        /// and timed out waiting for its answer must never fall back.
        ///
        /// @tag sandbox
        /// @spec specs/Sandboxing/Local-Sandboxing-on-macOS.md
        #[tokio::test]
        #[serial_test::parallel(env)]
        async fn a_daemon_that_accepts_after_the_bound_does_not_fall_back() {
            let log = test_log("accepts-late");
            let _failure_log = FailureLog(log.clone());
            let temp = tempfile::tempdir().expect("daemon socket dir");
            let socket = temp.path().join("daemon.sock");
            let accept_bound = Duration::from_millis(300);
            let daemon = spawn_stand_in_daemon(
                socket.clone(),
                StandIn::AcceptLate(accept_bound + Duration::from_millis(700)),
            );

            let (result, local_runs, _) = launch_with_accept_bound(&socket, accept_bound).await;
            let (session, attached) = daemon.join().expect("stand-in daemon");
            std::fs::write(
                &log,
                format!(
                    "session={session}\nattached={attached}\nresult={:?}\nlocal_runs={local_runs}\n",
                    result.as_ref().map_err(|e| format!("{e:#}"))
                ),
            )
            .expect("write test log");

            assert_eq!(
                local_runs,
                0,
                "the local launcher ran the command; log={}",
                log.display()
            );
            let error = result.expect_err("an unanswered launch is a failed launch");
            assert!(
                format!("{error:#}").contains("it may have started the command"),
                "{error:#}; log={}",
                log.display()
            );
            assert!(
                !attached,
                "the late daemon could still attach to an abandoned session; log={}",
                log.display()
            );
        }
    }

    /// The status `ah sandbox` exits with for a failed command is the
    /// command's (`specs/CLI/sandbox.md` § Exit Codes): its code, `128 + N`
    /// for signal `N`, and the daemon's shell-convention code as reported,
    /// except one no process can exit with.
    ///
    /// @tag sandbox
    /// @spec specs/CLI/sandbox.md
    #[cfg(unix)]
    #[test]
    fn a_failed_sandbox_command_exits_with_its_own_status() {
        use std::os::unix::process::ExitStatusExt as _;
        let exited = SandboxCommandFailed::from_status(std::process::ExitStatus::from_raw(7 << 8));
        assert_eq!(exited.exit_code(), 7, "{exited}");
        let killed =
            SandboxCommandFailed::from_status(std::process::ExitStatus::from_raw(libc::SIGTERM));
        assert_eq!(killed.exit_code(), 128 + libc::SIGTERM, "{killed}");
        assert_eq!(SandboxCommandFailed::from_daemon_code(137).exit_code(), 137);
        assert_eq!(SandboxCommandFailed::from_daemon_code(256).exit_code(), 1);
        assert_eq!(SandboxCommandFailed::from_daemon_code(-1).exit_code(), 1);
        // `main` finds it under the context the workspace clean-up adds.
        let wrapped = anyhow::Error::new(exited).context("workspace cleanup failed");
        assert_eq!(
            wrapped
                .downcast_ref::<SandboxCommandFailed>()
                .map(SandboxCommandFailed::exit_code),
            Some(7)
        );
    }

    #[cfg(target_os = "macos")]
    mod signal_forwarding {
        //! The forwarders `ah sandbox`'s macOS arm installs for its workload
        //! — the stand-in's (`run_seatbelt_stand_in`) and the daemon
        //! session's (`launch_via_daemon`) — end with the launch.
        //!
        //! Each test runs in its own process (nextest), so the signals it
        //! sends to itself reach no other test. Once a `signal-hook`
        //! registration is gone its handler stays installed with no action,
        //! so such a signal is then ignored rather than ending the test.
        use super::*;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::time::{Duration, Instant};

        /// Sets its flag when dropped: the forwarder's closure is dropped
        /// only when its thread has ended.
        struct DroppedWithThread(Arc<AtomicBool>);

        impl Drop for DroppedWithThread {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }

        fn wait_until(bound: Duration, mut done: impl FnMut() -> bool) -> bool {
            let started = Instant::now();
            while started.elapsed() < bound {
                if done() {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            done()
        }

        /// A dropped [`SignalForwarder`] has joined its thread and no longer
        /// runs its action for the signal it registered.
        ///
        /// Ablation: empty `SignalForwarder`'s `Drop`, and the second signal
        /// is still handled and the thread still runs.
        ///
        /// @tag sandbox
        /// @spec specs/Sandboxing/Local-Sandboxing-on-macOS.md
        #[test]
        fn a_dropped_signal_forwarder_is_unregistered_and_joined() {
            let handled = Arc::new(AtomicUsize::new(0));
            let thread_ended = Arc::new(AtomicBool::new(false));
            let sentinel = DroppedWithThread(Arc::clone(&thread_ended));
            let counter = Arc::clone(&handled);
            let forwarder = SignalForwarder::start("test-forwarder", &[libc::SIGUSR2], move |_| {
                let _ = &sentinel;
                counter.fetch_add(1, Ordering::SeqCst);
            })
            .expect("register SIGUSR2");

            // SAFETY: a signal to this test's own process, which handles it.
            unsafe { libc::kill(libc::getpid(), libc::SIGUSR2) };
            assert!(
                wait_until(Duration::from_secs(5), || handled.load(Ordering::SeqCst)
                    == 1),
                "the forwarder did not handle the first signal"
            );

            drop(forwarder);
            assert!(
                thread_ended.load(Ordering::SeqCst),
                "dropping the forwarder did not end its thread"
            );
            // SAFETY: as above; with the registration gone it is ignored.
            unsafe { libc::kill(libc::getpid(), libc::SIGUSR2) };
            std::thread::sleep(Duration::from_millis(300));
            assert_eq!(
                handled.load(Ordering::SeqCst),
                1,
                "a dropped forwarder still handled a signal"
            );
        }

        /// A stand-in whose wait is abandoned (its future dropped, as a
        /// library caller's timeout or `select!` does) stops forwarding to
        /// its command: a `SIGHUP` this process receives afterwards no
        /// longer reaches the command.
        ///
        /// SEC-498: with the network allowed, the profile denies every port a
        /// desktop session's Appium server can listen on and the Mac2
        /// WebDriverAgent port; with the network denied nothing is added
        /// (nothing on loopback is reachable anyway).
        ///
        /// @tag sandbox
        /// @spec specs/Sandboxing/Local-Sandboxing-on-macOS.md
        #[test]
        fn a_network_allowed_profile_denies_the_desktop_automation_ports() {
            let build = |allow_network: bool| {
                configure_macos_launcher(
                    vec!["/usr/bin/true".to_owned()],
                    allow_network,
                    None,
                    None,
                    &[],
                    ah_macos_launcher::MmapExecPolicy::Allow,
                    &[],
                    &[],
                    &[],
                    &[],
                )
            };
            let allowed = build(true);
            for port in crate::use_cmd::desktop::appium_server::sandbox_denied_loopback_ports() {
                assert!(
                    allowed.deny_loopback_tcp_ports.contains(&port),
                    "port {port} is reachable from a network-allowed sandbox"
                );
            }
            assert!(build(false).deny_loopback_tcp_ports.is_empty());
        }

        /// Ablation: hold the forwarder without a guard (the thread and
        /// handle closed only after `child.wait()` returns, as before), and
        /// the `SIGHUP` is passed on and ends the command.
        ///
        /// @tag sandbox
        /// @spec specs/Sandboxing/Local-Sandboxing-on-macOS.md
        #[tokio::test]
        async fn an_abandoned_stand_in_stops_forwarding_to_its_command() {
            let temp = tempfile::tempdir().expect("tempdir");
            let dir = temp.path().canonicalize().expect("canonical tempdir");
            let pid_file = dir.join("pid");
            // The production profile of `ah sandbox`, with the test's
            // directory as its read-write workspace.
            let config = configure_macos_launcher(
                vec![
                    "/bin/sh".to_owned(),
                    "-c".to_owned(),
                    r#"echo $$ > "$0.tmp" && mv "$0.tmp" "$0" && exec /bin/sleep 60"#.to_owned(),
                    pid_file.to_string_lossy().into_owned(),
                ],
                false,
                Some(&dir),
                None,
                &[],
                ah_macos_launcher::MmapExecPolicy::Allow,
                &[],
                std::slice::from_ref(&dir),
                &[],
                &[],
            );

            let stand_in = tokio::spawn(run_seatbelt_stand_in(config, &[]));
            let mut pid: Option<libc::pid_t> = None;
            let started = Instant::now();
            while pid.is_none() && started.elapsed() < Duration::from_secs(20) {
                pid = std::fs::read_to_string(&pid_file)
                    .ok()
                    .and_then(|text| text.trim().parse().ok());
                if pid.is_none() {
                    if stand_in.is_finished() {
                        let result = stand_in.await;
                        panic!("the stand-in ended before its command wrote its PID: {result:?}");
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            }
            let pid = pid.expect("the sandboxed command wrote its PID");
            stand_in.abort();
            let _ = stand_in.await;

            // SAFETY: a signal to this test's own process; the stand-in's
            // registration, gone, would have passed it on to `pid`.
            unsafe { libc::kill(libc::getpid(), libc::SIGHUP) };
            std::thread::sleep(Duration::from_millis(500));
            let mut status = 0;
            // SAFETY: `pid` is this test's own child (the abandoned
            // command); `WNOHANG` answers 0 while it runs.
            let waited = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
            let still_running = waited == 0;
            // Clean up the command this test started, by the PID it learned.
            if still_running {
                // SAFETY: as above.
                unsafe {
                    libc::kill(pid, libc::SIGKILL);
                    libc::waitpid(pid, &mut status, 0);
                }
            }
            assert!(
                still_running,
                "the abandoned stand-in still forwarded SIGHUP to its command \
                 (waitpid={waited}, status={status:#x})"
            );
        }
    }

    #[cfg(target_os = "macos")]
    mod user_keychains {
        //! SDS-AREQ16 (`specs/Sensitive-Data-Sources.md`): no macOS sandbox
        //! profile lets a workload reach the user's Keychains, where the
        //! daemon key lives. The kernel-enforced measurement is the ignored
        //! `a_keychain_item_is_out_of_a_sandboxed_workloads_reach` in
        //! `tests/macos_sandbox_agent_harbor_state.rs`; this checks the
        //! profile both launchers build from, without touching a Keychain.
        use super::*;
        use crate::test_env::{EnvSnapshot, TestUserProfile};

        /// `configure_macos_launcher` denies reading the Keychains directory
        /// of the account the process runs as (from the password database)
        /// and of `HOME` when that is another directory, as `ah agent start`
        /// runs with an isolated `HOME` in tests and could with one in use.
        ///
        /// Ablation: drop the Keychain denial from `configure_macos_launcher`
        /// and neither directory is denied.
        ///
        /// @tag sandbox
        /// @tag sds3
        /// @tag security
        /// @spec specs/Sensitive-Data-Sources.md
        #[test]
        #[serial_test::serial(env)]
        fn every_macos_profile_denies_the_users_keychains() {
            let _env = EnvSnapshot::take();
            let _profile = TestUserProfile::enter();
            let isolated = tempfile::tempdir().expect("isolated home");
            let isolated = isolated.path().canonicalize().expect("canonical home");
            std::env::set_var("HOME", &isolated);
            let account_home = nix::unistd::User::from_uid(nix::unistd::getuid())
                .expect("password database")
                .expect("an entry for this account")
                .dir;
            assert_ne!(
                account_home, isolated,
                "the isolated HOME must differ from the account's"
            );

            let config = configure_macos_launcher(
                vec!["/usr/bin/true".to_owned()],
                true,
                None,
                None,
                &[],
                ah_macos_launcher::MmapExecPolicy::Allow,
                &[],
                &[],
                &[],
                &[],
            );
            for home in [&account_home, &isolated] {
                let keychains = home.join("Library").join("Keychains");
                for form in seatbelt_path_forms(&keychains) {
                    let form = form.to_string_lossy().into_owned();
                    assert!(
                        config.deny_read.contains(&form),
                        "{form} is not denied; the profile denies {:#?}",
                        config.deny_read
                    );
                }
            }
        }
    }

    #[cfg(target_os = "macos")]
    mod library_logs {
        //! MACSB-AREQ3 (`specs/Sandboxing/Local-Sandboxing-on-macOS.md`):
        //! `~/Library/Logs` stays readable and writable in the macOS default
        //! sandbox, Agent Harbor's own logs there included.
        use super::*;
        use crate::test_env::{EnvSnapshot, TestUserProfile};

        /// The profile `configure_macos_launcher` builds (the base of `ah
        /// sandbox`'s approach 2 and of `ah <agent>`), with Agent Harbor's
        /// hidden set denied as both arms deny it, lets the workload read
        /// `agent-harbor.log`, append to it, create another log and a log
        /// directory under `~/Library/Logs`; and neither hidden set names a
        /// path there. Enforced by the kernel: the command runs under the
        /// profile through `sandbox-exec`.
        ///
        /// The home is made beside this test binary, outside every location
        /// the profile grants writes to on its own (`/tmp`, `/var/folders`,
        /// `/dev`, the workspace), and the command also tries to write a
        /// sibling of `Logs`: that write must fail, so the logs are writable
        /// by their own grant, not by an accident of where the home is.
        ///
        /// Ablation: drop the `~/Library/Logs` allowance from
        /// `configure_macos_launcher` and the append fails (exit 11).
        ///
        /// @tag sandbox
        /// @spec specs/Sandboxing/Local-Sandboxing-on-macOS.md
        #[test]
        #[serial_test::serial(env)]
        fn the_default_profile_keeps_library_logs_read_write() {
            let _env = EnvSnapshot::take();
            let _profile = TestUserProfile::enter();
            let beside_binary = std::env::current_exe()
                .expect("test binary path")
                .parent()
                .expect("test binary directory")
                .to_path_buf();
            let home_root = tempfile::Builder::new()
                .prefix("ah-library-logs-home-")
                .tempdir_in(&beside_binary)
                .expect("home beside the test binary");
            let home = home_root.path().canonicalize().expect("canonical home");
            for granted in [
                "/tmp",
                "/private/tmp",
                "/var/folders",
                "/private/var/folders",
            ] {
                assert!(
                    !home.starts_with(granted),
                    "the home {} is under {granted}, which the profile grants anyway",
                    home.display()
                );
            }
            let logs = home.join("Library").join("Logs");
            let sibling = home.join("Library").join("Preferences");
            std::fs::create_dir_all(&logs).expect("create Library/Logs");
            std::fs::create_dir_all(&sibling).expect("create Library/Preferences");
            std::fs::write(logs.join("agent-harbor.log"), "before\n").expect("seed the log");
            let workspace = tempfile::tempdir().expect("workspace");
            let workspace = workspace.path().canonicalize().expect("canonical workspace");
            std::env::set_var("HOME", &home);

            let hidden_by_ah_sandbox =
                ah_domain_types::agent_harbor_state::host_agent_harbor_sensitive_paths();
            let hidden_by_ah_agent =
                agent_harbor_hidden_state_paths(&[]).expect("no link to a needed directory");
            for path in hidden_by_ah_sandbox.iter().chain(&hidden_by_ah_agent) {
                assert!(
                    !path.starts_with(&logs) && !logs.starts_with(path),
                    "the hidden set names {}, which covers or is inside {}",
                    path.display(),
                    logs.display()
                );
            }

            let script = r#"logs="$0"; other="$1"
cat "$logs/agent-harbor.log" >/dev/null || exit 10
printf 'appended\n' >> "$logs/agent-harbor.log" || exit 11
printf 'nested\n' > "$logs/nested-ah.log" || exit 12
mkdir -p "$logs/agent-harbor/worktree" || exit 13
if printf x > "$other/probe" 2>/dev/null; then exit 20; fi
exit 0"#;
            let mut config = configure_macos_launcher(
                vec![
                    "/bin/sh".to_owned(),
                    "-c".to_owned(),
                    script.to_owned(),
                    logs.to_string_lossy().into_owned(),
                    sibling.to_string_lossy().into_owned(),
                ],
                false,
                Some(&workspace),
                None,
                &[],
                ah_macos_launcher::MmapExecPolicy::Allow,
                &[],
                &[],
                &[],
                &[],
            );
            for path in hidden_by_ah_sandbox.iter().chain(&hidden_by_ah_agent) {
                config = config.deny_read(path.to_string_lossy().into_owned());
            }
            let output = ah_macos_launcher::stand_in_command(config)
                .expect("the sandboxed command")
                .output()
                .expect("run the sandboxed command");
            assert_eq!(
                output.status.code(),
                Some(0),
                "the sandboxed command failed (10 read, 11 append, 12 create, 13 mkdir, \
                 20 the control write outside Logs succeeded); stderr: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(
                std::fs::read_to_string(logs.join("agent-harbor.log")).expect("read the log"),
                "before\nappended\n"
            );
            assert!(logs.join("nested-ah.log").is_file());
            assert!(logs.join("agent-harbor").join("worktree").is_dir());
            assert!(!sibling.join("probe").exists());
        }
    }

    #[cfg(target_os = "macos")]
    fn create_exec_stub(dir: &Path, name: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;

        let path = dir.join(name);
        std::fs::write(&path, b"#!/bin/sh\nexit 0\n").unwrap();
        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&path, perms).unwrap();
        path
    }

    /// Tests command rewrite substitutes sandbox tools for SIP binaries.
    #[cfg(target_os = "macos")]
    #[test]
    #[serial_test::parallel(env)]
    fn rewrite_command_uses_sandbox_tools_for_sip_binary() {
        let temp = tempfile::tempdir().unwrap();
        let tools_bin = temp.path().join("bin");
        std::fs::create_dir_all(&tools_bin).unwrap();
        let sandbox_bash = create_exec_stub(&tools_bin, "bash");

        let rewritten = rewrite_command_with_sandbox_tools(
            vec!["/bin/bash".into(), "-c".into(), "echo".into()],
            Some(temp.path()),
            "/bin:/usr/bin",
        );

        assert_eq!(rewritten[0], sandbox_bash.to_string_lossy());
        assert_eq!(rewritten[1], "-c");
    }

    /// Tests command rewrite preserves non-SIP binaries unchanged.
    #[cfg(target_os = "macos")]
    #[test]
    #[serial_test::parallel(env)]
    fn rewrite_command_leaves_non_sip_binary_intact() {
        let temp = tempfile::tempdir().unwrap();
        let homebrew_bin = temp.path().join("homebrew").join("bin");
        std::fs::create_dir_all(&homebrew_bin).unwrap();
        create_exec_stub(&homebrew_bin, "bash");

        let rewritten = rewrite_command_with_sandbox_tools(
            vec!["bash".into()],
            Some(temp.path()),
            &format!("{}:/bin", homebrew_bin.to_string_lossy()),
        );

        assert_eq!(rewritten[0], "bash");
    }

    /// Tests sandbox tools discovery finds bundle in nix store.
    #[cfg(target_os = "macos")]
    #[test]
    #[serial_test::parallel(env)]
    fn discover_sandbox_tools_dir_finds_nix_store_bundle() {
        // Skip if no sandbox-tools package is present (e.g., CI without nix store)
        if !std::path::Path::new("/nix/store").exists() {
            return;
        }

        let dir = discover_sandbox_tools_dir();
        if let Some(path) = dir {
            assert!(
                path.to_string_lossy().contains("sandbox-tools"),
                "expected sandbox-tools path, got {}",
                path.display()
            );
        } else {
            panic!("sandbox-tools dir not discovered from /nix/store");
        }
    }

    /// Tests that the relative-path discovery logic correctly resolves a
    /// sandbox-tools directory placed adjacent to the binary, as in a macOS
    /// app bundle layout (Contents/Resources/cli/ah-arm64 + Contents/Resources/sandbox-tools/).
    #[test]
    #[serial_test::parallel(env)]
    #[cfg(target_os = "macos")]
    fn discover_sandbox_tools_dir_via_relative_path() {
        // Create a temp directory mimicking the macOS app bundle layout:
        //   tmp/cli/ah-arm64          (dummy executable)
        //   tmp/sandbox-tools/bin/    (directory marker)
        let tmp = tempfile::tempdir().unwrap();
        let cli_dir = tmp.path().join("cli");
        std::fs::create_dir_all(&cli_dir).unwrap();
        let sandbox_bin_dir = tmp.path().join("sandbox-tools").join("bin");
        std::fs::create_dir_all(&sandbox_bin_dir).unwrap();

        // Create a dummy executable in cli/ (not used for current_exe, just structure)
        let dummy_exe = cli_dir.join("ah-arm64");
        std::fs::write(&dummy_exe, "#!/bin/sh\n").unwrap();

        // Note: We cannot easily redirect current_exe() to our temp directory, so
        // this test verifies the path resolution logic that discover_sandbox_tools_dir
        // uses: from the binary's parent (cli/), go up one level (..) and into sandbox-tools/.
        let expected = tmp.path().join("sandbox-tools");
        let parent = cli_dir.as_path(); // simulates canonical.parent() in the real code
        let sandbox_path = parent.join("..").join("sandbox-tools");
        let resolved = sandbox_path.canonicalize().unwrap();
        assert!(resolved.is_dir(), "sandbox-tools directory should exist");
        assert!(
            resolved.join("bin").is_dir(),
            "sandbox-tools/bin directory should exist"
        );
        assert_eq!(
            resolved,
            expected.canonicalize().unwrap(),
            "resolved path should match the expected sandbox-tools directory"
        );
    }

    /// Both ways an explicit `--fs-snapshots agentharborfs` request can miss
    /// must reach the operator through the same sentence.
    ///
    /// Regression: when the AgentHarborFS control plane was simply not running,
    /// the request was accepted by capability detection and then failed while
    /// initializing, so the CLI reported a bare
    /// `AgentHarborFS provider failed: <socket errno>` — while the very same
    /// situation, arrived at through the capability-score branch instead,
    /// already had an actionable sentence. Which of the two an operator saw
    /// depended on an internal detail they cannot observe.
    #[test]
    #[serial_test::parallel(env)]
    fn explicit_agentharborfs_request_failure_reports_the_unavailable_sentence() {
        let cause = ah_fs_snapshots::Error::provider(
            "start a new AgentHarborFS daemon: failed to launch AgentHarborFS interpose \
             daemon via supervisor: Failed to connect to daemon",
        );
        let rendered = format!("{:#}", agentharborfs_explicit_request_unavailable(cause));
        assert!(
            rendered.contains("AgentHarborFS provider explicitly requested but not available"),
            "an explicitly requested provider that fails to initialize must lead with the \
             canonical sentence, got: {rendered}"
        );
        assert!(
            rendered.contains("failed to launch AgentHarborFS interpose daemon via supervisor"),
            "the underlying cause must survive in the error chain, got: {rendered}"
        );
    }

    /// Tests AgentHarborFS sandbox provider flags and execution on macOS.
    ///
    /// macOS uses the Interpose provider which doesn't require the test
    /// to run from inside a pre-mounted FUSE filesystem.  Linux uses the
    /// FUSE provider, which requires the working directory to be inside
    /// the AgentHarborFS mount before `ah sandbox --fs-snapshots agentharborfs`
    /// will accept it — that's covered separately by the bench-self-host
    /// suite (`just bench-ah-self-host-all`) which sets the working dir
    /// inside the daemon-managed mount.  Keeping this test macOS-only
    /// avoids a misleading failure on Linux where the test runs from the
    /// crate source dir.
    #[cfg(target_os = "macos")]
    #[test]
    #[serial_test::parallel(env)]
    fn test_sandbox_workspace_agentharborfs() {
        use ah_process_output::ReliableOutput;
        // Test the new --fs-provider and --agentharborfs-socket flags
        // This test exercises the end-to-end sandbox command with AgentHarborFS provider
        use std::process::Command;

        // Build path to the ah binary
        let cargo_manifest_dir = env!("CARGO_MANIFEST_DIR");
        let workspace_root = if cargo_manifest_dir.contains("/crates/") {
            std::path::PathBuf::from(&cargo_manifest_dir).join("../..")
        } else {
            std::path::PathBuf::from(&cargo_manifest_dir)
        };
        // Honor CARGO_TARGET_DIR (relative paths resolve against the workspace
        // root); fall back to `<workspace>/target`.
        let target_dir = match std::env::var_os("CARGO_TARGET_DIR") {
            Some(dir) => {
                let path = std::path::PathBuf::from(dir);
                if path.is_absolute() {
                    path
                } else {
                    workspace_root.join(path)
                }
            }
            None => workspace_root.join("target"),
        };
        let binary_path = target_dir.join("debug/ah");
        if !binary_path.exists() {
            skip_void!("ah binary not built; run: cargo build -p ah-cli");
        }

        // Test 1: AgentHarborFS provider explicitly requested (may fail if not available)
        let mut cmd = Command::new(&binary_path);
        cmd.args([
            "sandbox",
            "--fs-snapshots",
            "agentharborfs",
            "--",
            "echo",
            "agentharborfs test",
        ]);

        let output = cmd
            .reliable_output()
            .expect("Failed to run ah sandbox with agentharborfs command");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);

        println!("AgentHarborFS sandbox stdout: {}", stdout);
        if !stderr.is_empty() {
            println!("AgentHarborFS sandbox stderr: {}", stderr);
        }

        // The command should attempt to run (may fail due to missing AgentHarborFS support or permissions)
        if !output.status.success() {
            // Common expected failures in test environments:
            // - AgentHarborFS provider not available or not compiled
            // - Insufficient permissions for sandboxing
            // - Missing kernel features
            assert!(
                stderr.contains("AgentHarborFS provider explicitly requested but not available")
                    || stderr.contains("AgentHarborFS provider requested but not compiled")
                    || stderr.contains("permission denied")
                    || stderr.contains("Operation not permitted")
                    || stderr
                        .contains("Sandbox functionality is only available on Linux and macOS")
                    || stderr.contains("Failed to prepare AgentHarborFS workspace"),
                "Unexpected failure: stdout={}, stderr={}",
                stdout,
                stderr
            );
            println!(
                "⚠️  AgentHarborFS sandbox command failed as expected in test environment (missing provider/permissions)"
            );
        } else {
            println!("✅ AgentHarborFS sandbox command executed successfully");
            // Verify the expected output from the echo command
            assert!(
                stdout.contains("agentharborfs test"),
                "Expected 'agentharborfs test' in output, got: {}",
                stdout
            );
        }

        // Test 2: Disable provider (should always work)
        let mut cmd_disable = Command::new(&binary_path);
        cmd_disable.args([
            "sandbox",
            "--fs-snapshots",
            "disable",
            "--",
            "echo",
            "disable test",
        ]);

        let output_disable = cmd_disable
            .reliable_output()
            .expect("Failed to run ah sandbox with disable command");
        let stdout_disable = String::from_utf8_lossy(&output_disable.stdout);
        let stderr_disable = String::from_utf8_lossy(&output_disable.stderr);

        println!("Disable sandbox stdout: {}", stdout_disable);
        if !stderr_disable.is_empty() {
            println!("Disable sandbox stderr: {}", stderr_disable);
        }

        // Disable provider should work on both Linux and macOS
        if !output_disable.status.success() {
            assert!(
                stderr_disable
                    .contains("Sandbox functionality is only available on Linux and macOS"),
                "Disable provider should work on Linux/macOS: stdout={}, stderr={}",
                stdout_disable,
                stderr_disable
            );
            println!("⚠️  Sandbox disable test skipped (not on Linux/macOS)");
        } else {
            println!("✅ Disable provider sandbox executed successfully");
            // Verify the expected output from the echo command
            assert!(
                stdout_disable.contains("disable test"),
                "Expected 'disable test' in output, got: {}",
                stdout_disable
            );
        }

        println!("✅ AgentHarborFS provider CLI integration test completed");
        println!("   This test verifies that:");
        println!("   1. `--fs-provider agentharborfs` flag is accepted");
        println!("   2. `--fs-provider disable` flag works");
        println!("   3. Provider selection logic routes correctly");
        println!(
            "   Note: Full AgentHarborFS execution requires compiled agentharborfs feature and proper permissions"
        );
    }

    /// The environment `ah sandbox` hands its workload for the drain
    /// endpoints, on every arm that hosts them (Linux, and macOS since the
    /// Seatbelt arm hosts them too): a stale hand-off and the consumed
    /// declaration never reach the workload, the declared session is exported
    /// as `AH_SESSION_ID`, and each endpoint's variable is set once with the
    /// session it is scoped to. Without a declaration an ambient
    /// `AH_SESSION_ID` (the enclosing agent's) is left as it is.
    ///
    /// Fails if the macOS arm's daemon environment and its local launcher's
    /// inherited one could diverge from the Linux arm's (they share this
    /// function), or if a stale enclosing hand-off survives.
    ///
    /// @tag notifications
    /// @tag agent-notification-channel
    /// @tag unit
    #[test]
    fn the_drain_handoff_replaces_stale_names_and_exports_the_declared_session() {
        use crate::notification_drain as drain;
        let stale = |key: &str| (key.to_string(), "stale".to_string());
        let base = vec![
            stale(drain::ENV_NOTIFICATION_DRAIN_SOCKET),
            stale(drain::ENV_NOTIFICATION_TUI_DRAIN_SOCKET),
            stale(drain::ENV_NOTIFICATION_DRAIN_SESSION_ID),
            stale(drain::ENV_SANDBOX_SESSION_ID),
            ("AH_SESSION_ID".to_string(), "ses_enclosing".to_string()),
            ("PATH".to_string(), "/bin".to_string()),
        ];

        let mut declared = base.clone();
        drain_handoff_env(
            Some(" ses_declared "),
            [
                (drain::ENV_NOTIFICATION_DRAIN_SOCKET, "/s/hook".to_string()),
                (
                    drain::ENV_NOTIFICATION_DRAIN_SESSION_ID,
                    "ses_declared".to_string(),
                ),
                (
                    drain::ENV_NOTIFICATION_MONITOR_SOCKET,
                    "/s/monitor".to_string(),
                ),
                (
                    drain::ENV_NOTIFICATION_DRAIN_SESSION_ID,
                    "ses_declared".to_string(),
                ),
            ],
        )
        .apply_to(&mut declared);
        declared.sort();
        let mut expected = vec![
            (
                drain::ENV_NOTIFICATION_DRAIN_SOCKET.to_string(),
                "/s/hook".to_string(),
            ),
            (
                drain::ENV_NOTIFICATION_DRAIN_SESSION_ID.to_string(),
                "ses_declared".to_string(),
            ),
            (
                drain::ENV_NOTIFICATION_MONITOR_SOCKET.to_string(),
                "/s/monitor".to_string(),
            ),
            ("AH_SESSION_ID".to_string(), "ses_declared".to_string()),
            ("PATH".to_string(), "/bin".to_string()),
        ];
        expected.sort();
        assert_eq!(declared, expected);

        let mut undeclared = base;
        drain_handoff_env(None, []).apply_to(&mut undeclared);
        assert_eq!(
            undeclared,
            vec![
                ("AH_SESSION_ID".to_string(), "ses_enclosing".to_string()),
                ("PATH".to_string(), "/bin".to_string()),
            ]
        );
    }

    /// Agent Notification Channel M5: for a declared session, `ah sandbox`
    /// hosts one drain endpoint per reader — the hook's, the Active Proxy
    /// note's and the session's own monitor's — each handed down under its own
    /// variable, so a nested launch can use the ones its session needs. No
    /// declared session, none.
    ///
    /// Fails if the note's endpoint is not hosted (a statically sandboxed
    /// proxy is left with only the denied database write), if the monitor's is
    /// not (a statically sandboxed monitor could not record what it streams,
    /// and the note would deliver it again), or if two share a hand-off
    /// variable.
    ///
    /// @tag notifications
    /// @tag agent-notification-channel
    /// @tag unit
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_declared_session_gets_a_drain_endpoint_for_each_reader() {
        use crate::notification_drain::{
            DrainReader, ENV_NOTIFICATION_DRAIN_SOCKET, ENV_NOTIFICATION_MONITOR_SOCKET,
            ENV_NOTIFICATION_PROXY_DRAIN_SOCKET, ENV_NOTIFICATION_TUI_DRAIN_SOCKET,
        };
        let scratch = tempfile::tempdir().expect("tempdir");
        let database = scratch.path().join("daemon.sqlite");
        let endpoints =
            bind_sandbox_drain_endpoints(Some("ses_m5"), Some("org_a"), Some(&database));
        let readers: Vec<_> = endpoints.iter().map(|endpoint| endpoint.reader()).collect();
        assert_eq!(
            readers,
            [
                DrainReader::Hook,
                DrainReader::ProxyInject,
                DrainReader::Monitor,
                DrainReader::TuiInject
            ]
        );
        let variables: Vec<_> =
            endpoints.iter().map(|endpoint| endpoint.handoff_environment()[0].0).collect();
        assert_eq!(
            variables,
            [
                ENV_NOTIFICATION_DRAIN_SOCKET,
                ENV_NOTIFICATION_PROXY_DRAIN_SOCKET,
                ENV_NOTIFICATION_MONITOR_SOCKET,
                ENV_NOTIFICATION_TUI_DRAIN_SOCKET
            ]
        );
        let sockets: std::collections::BTreeSet<_> =
            endpoints.iter().map(|endpoint| endpoint.socket_path().to_path_buf()).collect();
        assert_eq!(sockets.len(), 4, "each reader has its own socket");
        assert!(
            bind_sandbox_drain_endpoints(None, Some("org_a"), Some(&database)).is_empty(),
            "no declared session, no endpoint"
        );
    }

    /// Department SaaS Connectors M3 review: a sandbox launched with no
    /// connector, on a state root no daemon ever ran for, finds the
    /// connector proposal directory and its approver credential already created
    /// by its launcher, before any workload process exists, on both launch
    /// paths (`ah agent start` builds its sandbox with
    /// `create_sandbox_from_args_with_cgroup_root`, `ah sandbox run` with
    /// `create_sandbox`). Before, the directory was created only at daemon start
    /// and on a launch with a connector, so such a workload could create
    /// `connector-proposals/approver.token` itself and the daemon would later
    /// adopt it. Nothing is mocked: the sandboxes are built (not started) and
    /// the directory is read from the real filesystem.
    ///
    /// @tag sandbox
    /// @tag unit
    /// @spec specs/Department-SaaS-Connectors.md
    #[cfg(target_os = "linux")]
    #[test]
    fn test_sandbox_without_connectors_creates_proposal_dir_before_the_workload_starts() {
        use ah_extensions::proposal::credential::APPROVER_TOKEN_FILE;
        use std::os::unix::fs::PermissionsExt as _;

        let scratch = tempfile::tempdir().expect("tempdir");
        let cgroup_root = scratch.path().join("cgroup");
        let workspace = scratch.path().join("workspace");
        std::fs::create_dir_all(&workspace).expect("workspace");
        let mode_of =
            |path: &Path| std::fs::metadata(path).expect("stat").permissions().mode() & 0o777;
        let assert_proposal_dir = |daemon_dir: &Path, path: &str| -> String {
            let proposal_dir = daemon_dir.join("connector-proposals");
            assert!(
                proposal_dir.is_dir(),
                "{path}: the proposal directory exists before the sandbox starts"
            );
            assert_eq!(
                mode_of(&proposal_dir),
                0o700,
                "{path}: the proposal directory is owner-only"
            );
            let token = proposal_dir.join(APPROVER_TOKEN_FILE);
            assert_eq!(
                mode_of(&token),
                0o600,
                "{path}: the credential is owner-only"
            );
            let text = std::fs::read_to_string(&token).expect("token");
            assert!(
                text.trim().len() >= 64,
                "{path}: the credential is the owner's 244 bits"
            );
            text
        };

        // `ah sandbox run`.
        let run_root = scratch.path().join("fresh-run-state");
        assert!(!run_root.exists(), "a state root no daemon ever ran for");
        let _sandbox = create_sandbox(SandboxArgs {
            allow_network: false,
            allow_containers: false,
            allow_kvm: false,
            seccomp: false,
            seccomp_debug: false,
            mount_rw: &[],
            overlay: &[],
            working_dir: Some(&workspace),
            cgroup: CgroupConfig {
                cgroup_root: cgroup_root.clone(),
                ..CgroupConfig::default()
            },
            static_mode: false,
            blacklist: &[],
            ipc_endpoint_dirs: &[],
            data_source_hidden: &[],
            host_view_hidden: &[],
            data_source_read_only: &[],
            agent_harbor_daemon_dir: Some(&run_root),
            allow_nested_sandbox: false,
        })
        .expect("ah sandbox run builds its sandbox");
        let first = assert_proposal_dir(&run_root, "ah sandbox run");

        // `ah agent start`.
        let start_root = scratch.path().join("fresh-start-state");
        let _sandbox = create_sandbox_from_args_with_cgroup_root(
            false,
            false,
            false,
            false,
            false,
            &[],
            &[],
            Some(&workspace),
            &[],
            &[],
            &[],
            &[],
            &[],
            cgroup_root,
            &resolve_sandbox_config_for_host(
                SandboxConfig::default(),
                &SandboxHostCapacity::detect(),
            ),
            SandboxMode::Dynamic,
            Some(&start_root),
            None,
        )
        .expect("ah agent start builds its sandbox");
        assert_proposal_dir(&start_root, "ah agent start");

        // A later launch (or the daemon starting) keeps the credential its
        // owner created: it is never replaced.
        initialize_connector_proposal_dir(Some(&run_root)).expect("again");
        assert_eq!(assert_proposal_dir(&run_root, "a later launch"), first);
    }

    /// `ah agent start`'s sandbox (a REST task's `blacklist-paths` and `ro-paths`
    /// through `--blacklist` / `--mount-ro`) is built hiding the blacklisted
    /// paths and binding the read-only ones read-only. Before, the builder
    /// passed an empty blacklist whatever it was given, so a task's hidden
    /// paths stayed readable. What the mounts then do is
    /// `sandbox-core`'s `carve_outs_under_a_hidden_root_keep_their_class_and_hide_their_siblings`.
    #[cfg(target_os = "linux")]
    #[test]
    fn agent_start_builds_its_sandbox_with_the_blacklist_and_the_read_only_paths() {
        let scratch = tempfile::tempdir().expect("tempdir");
        let cgroup_root = scratch.path().join("cgroup");
        let workspace = scratch.path().join("workspace");
        std::fs::create_dir_all(&workspace).expect("workspace");
        let hidden = scratch.path().join("traces");
        let own = hidden.join("own");
        let sandbox = create_sandbox_from_args_with_cgroup_root(
            false,
            false,
            false,
            false,
            false,
            &[],
            &[],
            Some(&workspace),
            &[],
            &[],
            &[],
            std::slice::from_ref(&own),
            std::slice::from_ref(&hidden),
            cgroup_root,
            &resolve_sandbox_config_for_host(
                SandboxConfig::default(),
                &SandboxHostCapacity::detect(),
            ),
            SandboxMode::Static,
            Some(&scratch.path().join("state")),
            None,
        )
        .expect("ah agent start builds its sandbox");
        let fs = sandbox.filesystem_config().expect("a filesystem configuration");
        let text = |p: &std::path::Path| p.to_string_lossy().to_string();
        assert!(fs.static_mode, "the static posture, the one that hides");
        assert_eq!(
            fs.blacklist_paths,
            vec![text(&hidden)],
            "the blacklist reaches the sandbox"
        );
        assert!(
            fs.readonly_bind_mounts.contains(&(text(&own), text(&own))),
            "the read-only path is bound read-only onto itself: {:?}",
            fs.readonly_bind_mounts
        );
    }

    /// Spec §5.4.3, "The shared build caches": a cache that is or contains
    /// the home, or that overlaps Agent Harbor's state, is never bound
    /// (the home would be writable on the host). Control: a build target
    /// inside the home is bound, and created when missing.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_shared_cache_never_exposes_a_home_or_the_state() {
        let scratch = tempfile::tempdir().expect("scratch");
        let base = std::fs::canonicalize(scratch.path()).expect("canonical scratch");
        let home = base.join("home");
        let state = home.join(".local/share/agent-harbor");
        std::fs::create_dir_all(&state).expect("state root");
        let binds = |target: &Path| {
            let target = target.to_string_lossy().to_string();
            let home_value = home.to_string_lossy().to_string();
            shared_build_cache_binds(&home, None, None, &[], |key| match key {
                "HOME" => Some(home_value.clone()),
                "CARGO_TARGET_DIR" => Some(target.clone()),
                _ => None,
            })
        };
        let own = home.join(".cache/target");
        assert_eq!(
            binds(&own),
            vec![own.clone()],
            "control: a target in the home is shared"
        );
        assert!(own.is_dir(), "control: the missing target was not created");
        for refused in [
            home.clone(),
            base.clone(),
            state.clone(),
            state.join("target"),
            home.join(".local/share"),
        ] {
            assert!(
                !binds(&refused).contains(&refused),
                "{} was shared although it exposes the home or the state",
                refused.display()
            );
        }
        assert!(
            !state.join("target").exists(),
            "a refused target was created"
        );
        // A daemon directory the environment no longer names (an
        // `ah agent start` removed `AH_HOME`), passed as `extra`: a target
        // inside it is not shared. Control: without it, the same target is.
        let daemon_dir = home.join(".cache/ah");
        let inside = daemon_dir.join("cargo-target/0123456789abcdef");
        std::fs::create_dir_all(&inside).expect("target in the daemon directory");
        let home_value = home.to_string_lossy().to_string();
        let inside_value = inside.to_string_lossy().to_string();
        let lookup = |key: &str| match key {
            "HOME" => Some(home_value.clone()),
            "CARGO_TARGET_DIR" => Some(inside_value.clone()),
            _ => None,
        };
        assert_eq!(
            shared_build_cache_binds(&home, None, None, &[], lookup),
            vec![inside.clone()],
            "control: without the daemon directory the target is shared"
        );
        assert!(
            !shared_build_cache_binds(&home, None, None, std::slice::from_ref(&daemon_dir), lookup)
                .contains(&inside),
            "a target inside the daemon directory was shared"
        );
        // A daemon directory that is the home itself counts for nothing.
        assert_eq!(
            shared_build_cache_binds(&home, None, None, std::slice::from_ref(&home), lookup),
            vec![inside.clone()],
            "a daemon directory that is the home refused the caches in it"
        );
    }

    /// Spec §5.4.3, "The shared build caches": a Cargo registry is shared
    /// together with Cargo's lock files, created when missing; where a lock
    /// is not a regular file, neither is shared.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_shared_registry_comes_with_cargos_locks() {
        let scratch = tempfile::tempdir().expect("scratch");
        let home = std::fs::canonicalize(scratch.path()).expect("canonical scratch");
        let cargo = home.join(".cargo");
        for dir in ["registry", "git"] {
            std::fs::create_dir_all(cargo.join(dir)).expect("registry");
        }
        let home_value = home.to_string_lossy().to_string();
        let binds = || {
            shared_build_cache_binds(&home, None, None, &[], |key| {
                (key == "HOME").then(|| home_value.clone())
            })
        };
        let lock = cargo.join(".package-cache");
        let mutate = cargo.join(".package-cache-mutate");
        assert_eq!(
            binds(),
            vec![
                lock.clone(),
                mutate.clone(),
                cargo.join("registry"),
                cargo.join("git")
            ]
        );
        assert!(
            lock.is_file() && mutate.is_file(),
            "the locks were not made"
        );
        // A lock its owner cannot open is repaired.
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&lock, std::fs::Permissions::from_mode(0o000)).expect("chmod");
        assert_eq!(binds().len(), 4);
        let mode = std::fs::metadata(&lock).expect("lock").permissions().mode();
        assert_eq!(mode & 0o777, 0o644);
        std::fs::remove_file(&lock).expect("remove the lock");
        std::os::unix::fs::symlink(home.join("elsewhere"), &lock).expect("link");
        assert_eq!(binds(), Vec::<PathBuf>::new());
        assert!(
            !home.join("elsewhere").exists(),
            "a file was made through a link"
        );
    }

    /// A link the workload plants at the temporary name of the status file,
    /// in a folder it can write, does not turn the launcher's write onto the
    /// file it names: that file keeps its content, and the record is written
    /// at the status file's own name.
    ///
    /// Falsifying mutation: write the temporary file by its path under one
    /// fixed name, `command-status.tmp` (`std::fs::write`), which follows the
    /// link. With a temporary name of its own the write never meets the link.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_link_planted_at_the_status_files_temporary_name_is_not_followed() {
        use std::os::unix::process::ExitStatusExt as _;
        let scratch = tempfile::tempdir().expect("scratch");
        let victim = scratch.path().join("the-persons-file");
        std::fs::write(&victim, "kept").expect("the person's file");
        let writable = scratch.path().join("run");
        std::fs::create_dir(&writable).expect("the run's folder");
        let status_file = writable.join("command-status.json");
        std::os::unix::fs::symlink(&victim, writable.join("command-status.tmp"))
            .expect("plant the link");
        write_command_status_file(&status_file, std::process::ExitStatus::from_raw(3 << 8))
            .expect("the record is written");
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "kept");
        let record: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&status_file).unwrap()).unwrap();
        assert_eq!(record, serde_json::json!({ "exitCode": 3 }));
        assert!(
            !std::fs::symlink_metadata(&status_file).unwrap().file_type().is_symlink(),
            "the record is a file of its own"
        );
    }

    /// No status is recorded when the cleanup of the sandbox's cgroup fails:
    /// then a process of the sandbox may still run, and the caller sees the
    /// launcher fail instead. (The command runs as PID 1 of its own PID
    /// namespace, so by the time its status is known the kernel has ended every
    /// process of that namespace, and none can see the record; what the order
    /// holds is that no record stands beside a failed cleanup.)
    ///
    /// Falsifying mutation: record the status before the cleanup.
    #[cfg(target_os = "linux")]
    #[test]
    fn no_status_is_recorded_when_the_cgroup_cleanup_fails() {
        use std::os::unix::process::ExitStatusExt as _;
        let scratch = tempfile::tempdir().expect("scratch");
        let status_file = scratch.path().join("command-status.json");
        let failed = record_after_cleanup(
            || anyhow::bail!("the cgroup is still populated"),
            Some((&status_file, std::process::ExitStatus::from_raw(3 << 8))),
        );
        assert!(
            failed.is_err(),
            "the failed cleanup is the launcher's failure"
        );
        assert!(
            !status_file.exists(),
            "a status was recorded beside a failed cleanup"
        );
    }

    /// Once the cleanup has succeeded the command's status is recorded, with
    /// the status the command ended with.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_status_is_recorded_once_the_cgroup_is_cleaned_up() {
        use std::os::unix::process::ExitStatusExt as _;
        let scratch = tempfile::tempdir().expect("scratch");
        let status_file = scratch.path().join("command-status.json");
        record_after_cleanup(
            || Ok(()),
            Some((&status_file, std::process::ExitStatus::from_raw(3 << 8))),
        )
        .expect("the cleanup succeeds");
        let record: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&status_file).unwrap()).unwrap();
        assert_eq!(record, serde_json::json!({ "exitCode": 3 }));
    }

    /// A link the workload plants at the status file's own name is replaced,
    /// not followed: the file it names keeps its content. A record planted
    /// there is replaced as well, and a directory at a fixed temporary name
    /// (`command-status.tmp`) does not stop the record.
    ///
    /// Falsifying mutations: write the record to the final name directly; give
    /// the temporary file one fixed name.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_link_planted_at_the_status_files_name_is_replaced() {
        use std::os::unix::process::ExitStatusExt as _;
        let scratch = tempfile::tempdir().expect("scratch");
        let victim = scratch.path().join("the-persons-file");
        std::fs::write(&victim, "kept").expect("the person's file");
        let status_file = scratch.path().join("command-status.json");
        std::os::unix::fs::symlink(&victim, &status_file).expect("plant the link");
        write_command_status_file(&status_file, std::process::ExitStatus::from_raw(9))
            .expect("the record is written");
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "kept");
        let record: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&status_file).unwrap()).unwrap();
        assert_eq!(record, serde_json::json!({ "signal": 9 }));

        std::fs::remove_file(&status_file).unwrap();
        std::fs::write(&status_file, br#"{"exitCode":0}"#).unwrap();
        std::fs::create_dir_all(scratch.path().join("command-status.tmp/x")).unwrap();
        write_command_status_file(&status_file, std::process::ExitStatus::from_raw(7 << 8))
            .expect("the record is written");
        let record: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&status_file).unwrap()).unwrap();
        assert_eq!(record, serde_json::json!({ "exitCode": 7 }));
    }
}
