// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah session run <SESSION_ID> [--tty] -- <COMMAND>`: run a command in a
//! session's workspace and runtime context, with the caller's own rights
//! (`specs/CLI/session.md` § "ah session run"; `specs/TUI-PRD.md` § Task
//! Window and Workspace Tools, "Where the tool runs").
//!
//! This is the one entry the session TUI's workspace tools (a terminal, a
//! changes viewer, an editor) run through, so it is the one place that knows
//! where a session's workspace is:
//!
//! - a **local** session: the command runs on this machine, directly, with the
//!   session's workspace as its working directory. It is a child of this
//!   process, which is the caller's, so it has the caller's rights: no sandbox
//!   is set up for it, whatever sandbox the session's agent runs under
//!   (`ah session run` is the user's tool, opened next to the agent's work).
//!   Its exit status is this command's. A direct launch's **AgentHarborFS**
//!   session whose branch is not bound over the source path (an interpose
//!   branch, or any AgentHarborFS branch off Linux) is one of these: its
//!   record names the host-visible branch directory its agent works in as
//!   the workspace (the interpose daemon's branch view, or the FSKit, WinFsp
//!   or FUSE-T mount), so the command runs in that directory, with no
//!   namespace (`sudo` keeps working). A directory that no longer exists is
//!   refused, never replaced by the source checkout.
//! - a local **snapshot** session — its workspace is a working copy bound
//!   over the source path inside the agent's mount namespace (a ZFS or Btrfs
//!   clone, or on Linux an AgentHarborFS branch made through the kernel
//!   transport), which the session record names as its bound clone — runs
//!   the command in a path-preserving view of that workspace: the working
//!   copy bound over the source path, exactly as `ah branch exec` presents a
//!   branch
//!   ([`crate::branch_context::run_in_bound_view`]). The command sees the
//!   agent's files at the agent's paths. It still has the caller's rights and
//!   environment and no sandbox policy; the view's user namespace is what
//!   keeps `sudo` from working in it (operator decision, 2026-11-29).
//! - a **devcontainer** or **VM** session: the command belongs inside the
//!   container or VM. Nothing records how to enter a session's guest today
//!   (no container id or VM id on the session, and `DispatchProcess` — the
//!   specified channel, `specs/Executor-Enrollment.md` § DispatchProcess — is
//!   not implemented), so until milestone M5 of the TUI Workspace Tools plan
//!   the command is refused with a non-zero exit, never run on the host in its
//!   place (operator decision, 2026-11-28).
//! - a **remote** session (one this machine does not run, found on a server):
//!   running on its executor over the attach channel is milestone M5 of the
//!   TUI Workspace Tools plan; until then it is refused with a non-zero exit.
//!
//! Where a session is resolved follows `ah session attach`: this machine
//! first, then the server the caller names or configured
//! ([`crate::session_attach_resolve::resolve_attach`]).

use std::path::{Path, PathBuf};

use ah_rest_api_contract::{RuntimeType, SESSION_WITHHELD_WORKSPACE, Session};
use anyhow::{Context, Result, bail};
use clap::Args;

use crate::config::Config;
use crate::rest_cli::{RestTarget, RestTargetArgs, TargetEndpoint, resolve_target_endpoint};

/// The milestone that brings `ah session run` to remote, devcontainer and VM
/// sessions, as each refusal names it.
pub const RUNTIME_SUPPORT_MILESTONE: &str = "M5 of the TUI Workspace Tools plan";

/// `ah session run` arguments.
#[derive(Args, Debug, Clone)]
pub struct SessionRunArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    /// The session whose workspace and runtime the command runs in.
    pub session_id: String,
    /// Allocate a terminal for an interactive tool. A local session's command
    /// runs in this command's own terminal, so it has one whenever this
    /// command does.
    #[arg(long = "tty", default_value_t = false)]
    pub tty: bool,
    /// The command: one argument is a command line for the user's shell;
    /// several are a program and its arguments, quoted for the shell as given
    /// (`ah session run <ID> <PROCESS> [ARGS...]`).
    #[arg(
        required = true,
        trailing_var_arg = true,
        allow_hyphen_values = true,
        value_name = "COMMAND"
    )]
    pub command: Vec<String>,
}

/// Where a session's command runs, as its record says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionRuntime {
    /// This machine, in `workspace`.
    Local { workspace: PathBuf },
    /// This machine, in a path-preserving view of a snapshot workspace: the
    /// clone at `clone` presented at `workspace`, the source path the agent
    /// sees it at.
    LocalSnapshot {
        /// The source path: where the agent sees its workspace, and where the
        /// command runs.
        workspace: PathBuf,
        /// The snapshot clone's own path on this machine, bound over
        /// `workspace` in the view.
        clone: PathBuf,
        /// The provider that made the clone (`zfs`, `btrfs`), as recorded.
        provider: String,
    },
    /// Inside the session's devcontainer.
    Devcontainer,
    /// Inside the session's VM.
    Vm,
    /// On another machine: the session's executor.
    Remote,
}

impl SessionRuntime {
    /// Classify a session this machine's daemon holds.
    ///
    /// The daemon's record says where the agent runs:
    ///
    /// - a devcontainer session has `runtime.type = devcontainer`, a
    ///   `devcontainer` workspace provider or devcontainer details (the
    ///   `vm-sessions/launch` pipeline records the first two,
    ///   `crates/ah-rest-server/src/handlers/vm_sessions.rs`);
    /// - a VM session has the `vm` workspace provider (same pipeline);
    /// - a session another machine registered with this daemon withholds its
    ///   working directory (`Session::withheld`): it runs there, not here;
    /// - a session whose record names a clone bound over its workspace path
    ///   (`workspace.boundClone`, written by the launch that prepared it,
    ///   `specs/CLI/README.md` § "Session Workspace Recording") at a path
    ///   other than `workspace.mountPath` is a snapshot session: it runs on
    ///   this machine, in the clone presented at `mountPath` (a ZFS or Btrfs
    ///   clone, or on Linux an AgentHarborFS kernel-transport branch, whose
    ///   recorded dataset is empty);
    /// - anything else runs on this machine, in `workspace.mountPath` — for a
    ///   direct AgentHarborFS launch whose branch is not bound (interpose, or
    ///   off Linux), the branch directory its agent works in, which the
    ///   launch records there.
    pub fn of(session: &Session) -> Self {
        let provider = session.workspace.snapshot_provider.trim();
        if session.runtime.runtime_type == RuntimeType::Devcontainer
            || provider.eq_ignore_ascii_case("devcontainer")
            || session.workspace.devcontainer_details.is_some()
        {
            return Self::Devcontainer;
        }
        if provider.eq_ignore_ascii_case("vm") {
            return Self::Vm;
        }
        if session.withholds(SESSION_WITHHELD_WORKSPACE) {
            return Self::Remote;
        }
        let workspace = PathBuf::from(&session.workspace.mount_path);
        // A clone recorded at the workspace path itself is not bound over
        // anything this command could present: it is entered where it is.
        let clone = session
            .workspace
            .bound_clone
            .as_ref()
            .map(|clone| clone.clone_path.trim())
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
            .filter(|clone| *clone != workspace);
        match clone {
            Some(clone) => Self::LocalSnapshot {
                workspace,
                clone,
                provider: provider.to_string(),
            },
            None => Self::Local { workspace },
        }
    }
}

/// The program and arguments that run `command` with the user's shell:
/// `$SHELL -c <line>` (`/bin/sh` when `SHELL` is unset; `%COMSPEC% /C <line>`
/// on Windows). One argument is the command line itself; several are quoted
/// for a POSIX shell word by word, so `ah session run <ID> sh -c 'exit 3'`
/// runs exactly that argv (on Windows they are joined with spaces, as `cmd`
/// has no quoting a program can rely on).
pub fn shell_invocation(command: &[String]) -> Result<(String, Vec<String>)> {
    let line = match command {
        [] => bail!("ah session run: no command was given"),
        [line] => line.clone(),
        argv if cfg!(windows) => argv.join(" "),
        argv => shell_words::join(argv),
    };
    if line.trim().is_empty() {
        bail!("ah session run: the command is empty");
    }
    let shell = ah_config_types::workspace_tools::login_shell_from_env();
    let flag = if cfg!(windows) { "/C" } else { "-c" };
    Ok((shell, vec![flag.to_string(), line]))
}

/// The `std::process::Command` that runs `command` in `workspace` on this
/// machine: the user's shell, the workspace as its working directory, this
/// process's environment and rights. Nothing of a sandbox is applied.
pub fn local_command(workspace: &Path, command: &[String]) -> Result<std::process::Command> {
    let (shell, args) = shell_invocation(command)?;
    let mut invocation = std::process::Command::new(shell);
    // `PWD` names the working directory for a shell's `pwd` and `cd -`; the
    // caller's own would otherwise be inherited and disagree with it.
    invocation.args(args).current_dir(workspace).env("PWD", workspace);
    Ok(invocation)
}

/// Run `command` in a local session's `workspace` and wait for it; returns
/// its exit status.
///
/// The command keeps this process's terminal, session and process group (it
/// runs in the caller's terminal, which is how a tool gets a TTY), and
/// termination signals sent to this process reach it
/// ([`ah_proc_contain::forward_signals::run_as_stand_in`]), so a pane closed
/// under it does not leave it running. Blocking: call it from a blocking
/// context.
pub fn run_local(workspace: &Path, command: &[String]) -> Result<std::process::ExitStatus> {
    let metadata = std::fs::metadata(workspace).with_context(|| {
        format!(
            "the session's workspace {} is not available on this machine",
            workspace.display()
        )
    })?;
    if !metadata.is_dir() {
        bail!(
            "the session's workspace {} is not a directory",
            workspace.display()
        );
    }
    let mut invocation = local_command(workspace, command)?;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let status = ah_proc_contain::forward_signals::run_as_stand_in(&mut invocation);
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let status = invocation.status();
    status.with_context(|| format!("could not start {:?}", invocation.get_program()))
}

/// Run `command` in a path-preserving view of a snapshot session's workspace
/// and wait for it; returns its exit status.
///
/// The view is planned and entered by the machinery `ah branch exec` uses
/// ([`crate::branch_context::plan_branch_view`],
/// [`crate::branch_context::run_in_bound_view`]): in a private user and mount
/// namespace the clone is bound over `workspace`, and the command runs there
/// with this process's environment and rights — no sandbox policy. Where no
/// bound view can be built (off Linux), the command runs at the clone's own
/// path, which holds the same files.
///
/// A session's clone is removed when the session ends, so a missing clone is
/// reported as such rather than the command being run in the source checkout,
/// which does not hold the agent's work.
pub async fn run_in_snapshot_view(
    session_id: &str,
    workspace: &Path,
    clone: &Path,
    provider: &str,
    command: &[String],
) -> Result<std::process::ExitStatus> {
    use crate::branch_context::BranchView;

    if !clone.is_dir() {
        bail!(
            "the workspace clone {} of session {session_id} is not available on this machine \
             (a session's clone is removed when the session ends)",
            clone.display()
        );
    }
    match crate::branch_context::plan_branch_view(clone, workspace, provider) {
        BranchView::BoundOverSourcePath {
            exec_path,
            source_path,
        } => {
            let (shell, args) = shell_invocation(command)?;
            let argv: Vec<std::ffi::OsString> =
                std::iter::once(shell).chain(args).map(std::ffi::OsString::from).collect();
            crate::branch_context::run_in_bound_view(
                session_id,
                &exec_path,
                &source_path,
                &source_path,
                &argv,
                Vec::new(),
                &mut |_| {},
            )
            .await
        }
        BranchView::AtProviderPath(path) => {
            let command = command.to_vec();
            tokio::task::spawn_blocking(move || run_local(&path, &command))
                .await
                .context("the command's waiter ended unexpectedly")?
        }
        BranchView::Interposed(_) => {
            bail!("ah session run: a snapshot workspace is never an interpose branch")
        }
    }
}

/// The exit code this command reports for the command's `status`: its own
/// code, or `128 + N` when signal `N` ended it, as a shell reports it.
pub fn exit_code(status: std::process::ExitStatus) -> i32 {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        ah_proc_contain::forward_signals::stand_in_exit_code(status)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        status.code().unwrap_or(1)
    }
}

/// Why a session's command was not run: the message for a runtime this
/// command cannot enter yet. `None` for a local session.
pub fn refusal(session_id: &str, runtime: &SessionRuntime) -> Option<String> {
    match runtime {
        SessionRuntime::Local { .. } | SessionRuntime::LocalSnapshot { .. } => None,
        SessionRuntime::Devcontainer => Some(format!(
            "session {session_id} runs inside a devcontainer; running a command inside a \
             session's devcontainer is not supported yet ({RUNTIME_SUPPORT_MILESTONE}), and it \
             is not run on this machine instead"
        )),
        SessionRuntime::Vm => Some(format!(
            "session {session_id} runs inside a VM; running a command inside a session's VM is \
             not supported yet ({RUNTIME_SUPPORT_MILESTONE}), and it is not run on this machine \
             instead"
        )),
        SessionRuntime::Remote => Some(format!(
            "session {session_id} runs on another machine; running a command in a remote \
             session is not supported yet ({RUNTIME_SUPPORT_MILESTONE})"
        )),
    }
}

/// Resolve where `session_id` runs: this machine's daemon first, then the
/// server the caller named or configured, through the attach's own
/// resolution order ([`crate::session_attach_resolve::resolve_attach`]).
async fn resolve_runtime(
    config: &Config,
    rest: &RestTargetArgs,
    session_id: &str,
) -> Result<SessionRuntime> {
    use crate::session_attach_resolve::{AttachRoute, ResolutionInputs, resolve_attach};

    // A direct `--api-base-url` bypasses this machine's daemon structurally
    // (`specs/Remote-Mode.md` §4); every other command asks it first, because
    // a local session is in no server's catalog.
    let direct = matches!(
        resolve_target_endpoint(rest, config),
        TargetEndpoint::DirectRemote(_)
    );
    let mut local_failure: Option<anyhow::Error> = None;
    let local_session = if direct {
        None
    } else {
        match RestTarget::this_machines_daemon().await {
            Ok(daemon) => match daemon.rest_client().get_session(session_id).await {
                Ok(session) => Some(session),
                Err(ah_rest_client::RestClientError::ServerError { status, .. })
                    if status == reqwest::StatusCode::NOT_FOUND =>
                {
                    None
                }
                Err(error) => {
                    local_failure = Some(anyhow::anyhow!(
                        "this machine's daemon did not answer for the session: {error}"
                    ));
                    None
                }
            },
            Err(error) => {
                local_failure = Some(error.context("this machine's daemon is not available"));
                None
            }
        }
    };

    let server = crate::session_cmd::attach_server_choice(config, rest);
    // The server is asked ONLY when this machine missed, as the attach does.
    let fleet_has_it = match (&local_session, &server) {
        (None, Some(value)) => {
            let target = rest.client_for_server(value, config)?;
            let origin = target.base_url().as_str().trim_end_matches('/').to_string();
            let mut backoff = crate::session_attach::FirstConnectBackoff::new(
                crate::session_attach::DEFAULT_FIRST_CONNECT_DEADLINE,
            );
            crate::session_cmd::session_exists_in_fleet(&target, session_id, &origin, &mut backoff)
                .await?
        }
        _ => false,
    };

    let inputs = ResolutionInputs {
        local_session_ids: local_session
            .as_ref()
            .map(|_| vec![session_id.to_string()])
            .unwrap_or_default(),
        server,
        token: None,
        base_url: None,
    };
    match resolve_attach(session_id, &inputs, |_| fleet_has_it) {
        Ok(AttachRoute::Local { .. }) => {
            let session = local_session.context("a local route without the session's record")?;
            Ok(SessionRuntime::of(&session))
        }
        // A session in the fleet, or a share link: both are another machine's.
        Ok(AttachRoute::Fleet { .. } | AttachRoute::Share { .. }) => Ok(SessionRuntime::Remote),
        // The daemon that could not be asked is the cause the user may need
        // to fix, so it is kept beneath the resolution's own message.
        Err(error) => Err(match local_failure {
            Some(failure) => failure.context(error.message()),
            None => anyhow::anyhow!("{}", error.message()),
        }),
    }
}

/// `ah session run`: resolve the session, run the command where it belongs,
/// and return the exit code this process should end with (the command's,
/// for a local session).
pub async fn handle_session_run(config: &Config, args: &SessionRunArgs) -> Result<i32> {
    if args.tty {
        tracing::debug!(
            session_id = %args.session_id,
            "--tty: a local session's command runs in this command's terminal"
        );
    }
    let runtime = resolve_runtime(config, &args.rest, &args.session_id).await?;
    if let Some(message) = refusal(&args.session_id, &runtime) {
        bail!("{message}");
    }
    let status = match runtime {
        SessionRuntime::Local { workspace } => {
            tracing::info!(
                session_id = %args.session_id,
                workspace = %workspace.display(),
                "running a command in the session's workspace"
            );
            let command = args.command.clone();
            tokio::task::spawn_blocking(move || run_local(&workspace, &command))
                .await
                .context("the command's waiter ended unexpectedly")??
        }
        SessionRuntime::LocalSnapshot {
            workspace,
            clone,
            provider,
        } => {
            tracing::info!(
                session_id = %args.session_id,
                workspace = %workspace.display(),
                clone = %clone.display(),
                "running a command in a path-preserving view of the session's snapshot workspace"
            );
            run_in_snapshot_view(
                &args.session_id,
                &workspace,
                &clone,
                &provider,
                &args.command,
            )
            .await?
        }
        _ => bail!("ah session run: no runtime to run the command in"),
    };
    Ok(exit_code(status))
}

#[cfg(test)]
mod tests {
    //! Pure classification and refusal tests: a session record is built in
    //! memory exactly as the daemon serves it (the `ah-rest-api-contract`
    //! type), so no daemon, container or VM is involved. Where a session's
    //! guest would be entered there is no mechanism to mock: these tests pin
    //! that such a session is classified as the guest it is and that its
    //! command is refused rather than run on the host.
    use super::*;
    use ah_rest_api_contract::{DevcontainerInfo, RuntimeConfig};

    fn session(provider: &str, runtime_type: RuntimeType, mount_path: &str) -> Session {
        let mut value = serde_json::json!({
            "id": "ses-1",
            "task": { "prompt": "p", "attachments": {}, "labels": {} },
            "agent": {
                "agent": { "software": "claude", "version": "latest" },
                "model": "default",
                "count": 1
            },
            "runtime": { "type": "local" },
            "workspace": { "snapshotProvider": provider, "mountPath": mount_path },
            "vcs": {},
            "status": "running",
            "createdAt": "2026-11-27T00:00:00Z",
            "updatedAt": "2026-11-27T00:00:00Z",
            "links": { "self": "/s", "events": "/e", "logs": "/l" }
        });
        value["runtime"] = serde_json::to_value(RuntimeConfig {
            runtime_type,
            devcontainer_path: None,
            resources: None,
        })
        .expect("runtime");
        serde_json::from_value(value).expect("a session record")
    }

    #[test]
    fn a_local_session_runs_in_its_workspace() {
        let local = session("in_place", RuntimeType::Local, "/work/repo");
        assert_eq!(
            SessionRuntime::of(&local),
            SessionRuntime::Local {
                workspace: PathBuf::from("/work/repo")
            }
        );
        assert_eq!(refusal("ses-1", &SessionRuntime::of(&local)), None);
    }

    #[test]
    fn a_session_with_a_clone_bound_over_its_workspace_runs_in_a_view_of_it() {
        let mut snapshot = session("zfs", RuntimeType::Local, "/work/repo");
        snapshot.workspace.bound_clone = Some(ah_rest_api_contract::BoundClone {
            clone_path: "/tmp/ah-zfs-clones/pool-repo-ah_branch_x".to_string(),
            dataset: "pool/repo-ah_branch_x".to_string(),
        });
        let runtime = SessionRuntime::of(&snapshot);
        assert_eq!(
            runtime,
            SessionRuntime::LocalSnapshot {
                workspace: PathBuf::from("/work/repo"),
                clone: PathBuf::from("/tmp/ah-zfs-clones/pool-repo-ah_branch_x"),
                provider: "zfs".to_string(),
            }
        );
        assert_eq!(refusal("ses-1", &runtime), None);

        // A clone recorded at the workspace path itself (a launch that runs
        // in the clone where it is) is entered there, as before; so is an
        // empty clone path.
        for clone_path in ["/work/repo", " "] {
            snapshot.workspace.bound_clone = Some(ah_rest_api_contract::BoundClone {
                clone_path: clone_path.to_string(),
                dataset: String::new(),
            });
            assert_eq!(
                SessionRuntime::of(&snapshot),
                SessionRuntime::Local {
                    workspace: PathBuf::from("/work/repo")
                },
                "{clone_path:?}"
            );
        }
    }

    /// A direct AgentHarborFS launch whose branch is not bound over the
    /// source path (interpose, or any transport off Linux) records the branch
    /// directory its agent works in as the workspace (provider
    /// `agentharborfs`, its transport in the provider metadata), with no
    /// bound clone: the command runs there directly.
    #[test]
    fn an_unbound_agentharborfs_session_runs_in_its_branch_directory() {
        for (transport, branch_dir) in [
            (
                "interpose",
                "/run/user/1000/rt/backstore-1-2-0/branch-view/branches/813fb0e1360c8da7",
            ),
            (
                "fskit",
                "/Volumes/agentharborfs-d2d91b8d/branches/3ca19cc1890942e8",
            ),
        ] {
            let mut afs = session("agentharborfs", RuntimeType::Local, branch_dir);
            afs.workspace.transport = Some(transport.to_string());
            let runtime = SessionRuntime::of(&afs);
            assert_eq!(
                runtime,
                SessionRuntime::Local {
                    workspace: PathBuf::from(branch_dir)
                },
                "{transport}"
            );
            assert_eq!(refusal("ses-1", &runtime), None, "{transport}");
        }
    }

    /// On Linux a direct AgentHarborFS kernel-transport launch records the
    /// source path as the workspace and the branch directory as its bound
    /// clone, with no dataset: the session is entered in the same
    /// path-preserving view as a ZFS or Btrfs clone, which the `agentharborfs`
    /// provider binds on Linux.
    #[test]
    fn a_kernel_transport_agentharborfs_session_runs_in_a_view_of_its_branch() {
        let branch_dir = "/run/user/1000/agentharborfs-d2d91b8d/branches/3ca19cc1890942e8";
        let mut afs = session("agentharborfs", RuntimeType::Local, "/work/repo");
        afs.workspace.transport = Some("fuse".to_string());
        afs.workspace.bound_clone = Some(ah_rest_api_contract::BoundClone {
            clone_path: branch_dir.to_string(),
            dataset: String::new(),
        });
        let runtime = SessionRuntime::of(&afs);
        assert_eq!(
            runtime,
            SessionRuntime::LocalSnapshot {
                workspace: PathBuf::from("/work/repo"),
                clone: PathBuf::from(branch_dir),
                provider: "agentharborfs".to_string(),
            }
        );
        assert_eq!(refusal("ses-1", &runtime), None);

        // The view `run_in_snapshot_view` plans for it binds the branch over
        // the source path on Linux.
        let source = tempfile::tempdir().expect("source");
        let branch = tempfile::tempdir().expect("branch");
        let view =
            crate::branch_context::plan_branch_view(branch.path(), source.path(), "agentharborfs");
        if cfg!(target_os = "linux") {
            assert_eq!(
                view,
                crate::branch_context::BranchView::BoundOverSourcePath {
                    exec_path: branch.path().to_path_buf(),
                    source_path: source.path().to_path_buf(),
                }
            );
        } else {
            assert_eq!(
                view,
                crate::branch_context::BranchView::AtProviderPath(branch.path().to_path_buf())
            );
        }
    }

    /// An AgentHarborFS branch the launch has removed is reported as
    /// missing, and the command is not run in the source checkout instead.
    #[tokio::test]
    async fn a_removed_agentharborfs_branch_is_reported_not_replaced_by_the_source() {
        let source = tempfile::tempdir().expect("source");
        let gone = source.path().join("branches").join("3ca19cc1890942e8");
        let marker = source.path().join("ran");
        let command = vec![format!("touch {}", marker.display())];
        let error = run_in_snapshot_view("ses-1", source.path(), &gone, "agentharborfs", &command)
            .await
            .expect_err("a removed branch is refused");
        let message = format!("{error:#}");
        assert!(message.contains("not available"), "{message}");
        assert!(message.contains(&gone.display().to_string()), "{message}");
        assert!(!marker.exists(), "the command must not run anywhere");
    }

    /// A branch directory that is gone (its mount was taken down) is
    /// refused: nothing runs, and nothing runs anywhere else instead.
    #[test]
    fn a_missing_branch_directory_is_refused_and_nothing_runs() {
        let scratch = tempfile::tempdir().expect("scratch");
        let gone = scratch.path().join("branches").join("3ca19cc1890942e8");
        let marker = scratch.path().join("ran");
        let command = vec![format!("touch {}", marker.display())];
        let error = run_local(&gone, &command).expect_err("a missing directory is refused");
        let message = format!("{error:#}");
        assert!(
            message.contains("is not available on this machine"),
            "{message}"
        );
        assert!(message.contains(&gone.display().to_string()), "{message}");
        assert!(!marker.exists(), "the command must not run anywhere");
    }

    /// The command runs in the branch directory itself, and its exit status
    /// is this command's.
    #[cfg(unix)]
    #[test]
    fn a_branch_directorys_command_runs_there_and_its_status_is_forwarded() {
        let branch = tempfile::tempdir().expect("branch directory");
        let status = run_local(branch.path(), &["pwd -P > seen; exit 5".to_string()])
            .expect("the command runs");
        assert_eq!(exit_code(status), 5);
        let seen = std::fs::read_to_string(branch.path().join("seen")).expect("pwd written");
        assert_eq!(
            PathBuf::from(seen.trim()),
            std::fs::canonicalize(branch.path()).expect("canonical")
        );
    }

    #[tokio::test]
    async fn a_snapshot_sessions_missing_clone_is_reported_not_replaced_by_the_source() {
        let source = tempfile::tempdir().expect("source");
        let gone = source.path().join("removed-clone");
        let error =
            run_in_snapshot_view("ses-1", source.path(), &gone, "zfs", &["true".to_string()])
                .await
                .expect_err("a removed clone is refused");
        let message = format!("{error:#}");
        assert!(message.contains("not available"), "{message}");
        assert!(
            message.contains("removed when the session ends"),
            "{message}"
        );
    }

    #[test]
    fn devcontainer_and_vm_sessions_are_routed_to_their_guest_and_refused_on_the_host() {
        for devcontainer in [
            session("in_place", RuntimeType::Devcontainer, "/w"),
            session("devcontainer", RuntimeType::Local, "/w"),
        ] {
            assert_eq!(
                SessionRuntime::of(&devcontainer),
                SessionRuntime::Devcontainer
            );
        }
        let mut detailed = session("in_place", RuntimeType::Local, "/w");
        detailed.workspace.devcontainer_details = Some(DevcontainerInfo {
            image: "img".to_string(),
            container_id: "c1".to_string(),
            workspace_folder: "/workspaces/w".to_string(),
        });
        assert_eq!(SessionRuntime::of(&detailed), SessionRuntime::Devcontainer);
        let vm = session("vm", RuntimeType::Local, "/home/agent/w");
        assert_eq!(SessionRuntime::of(&vm), SessionRuntime::Vm);

        for runtime in [SessionRuntime::Devcontainer, SessionRuntime::Vm] {
            let message = refusal("ses-1", &runtime).expect("refused");
            assert!(message.contains("not supported yet"), "{message}");
            assert!(message.contains("not run on this machine"), "{message}");
            assert!(message.contains("M5"), "{message}");
        }
    }

    #[test]
    fn another_machines_session_is_remote_and_names_the_milestone() {
        let mut registered = session("git_worktree", RuntimeType::Local, "");
        registered.withheld = vec![SESSION_WITHHELD_WORKSPACE.to_string()];
        assert_eq!(SessionRuntime::of(&registered), SessionRuntime::Remote);
        let message = refusal("ses-1", &SessionRuntime::Remote).expect("refused");
        assert!(message.contains("not supported yet"), "{message}");
        assert!(message.contains("M5"), "{message}");
    }

    #[test]
    fn the_shell_runs_one_line_as_given_and_several_words_quoted() {
        let (_, args) = shell_invocation(&["pwd && exit 3".to_string()]).expect("one line");
        assert_eq!(args.last().map(String::as_str), Some("pwd && exit 3"));
        #[cfg(unix)]
        {
            let (_, args) =
                shell_invocation(&["sh".to_string(), "-c".to_string(), "exit 3".to_string()])
                    .expect("several words");
            assert_eq!(args, ["-c", "sh -c 'exit 3'"]);
        }
        assert!(shell_invocation(&[]).is_err());
        assert!(shell_invocation(&["  ".to_string()]).is_err());
    }
}
