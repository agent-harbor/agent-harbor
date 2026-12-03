// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah server guest-runner`: the guest half of a guest session (Batch K2c-1,
//! `specs/Executor-Enrollment.md` §3.1.1, decisions D2, D3 and D7–D10).
//!
//! On a managed host configured for guest sessions, every session runs in a
//! guest VM of its own. The host's enrollment daemon keeps the executor's
//! identity and forwards each of the session's pull-RPCs into its guest
//! (`crate::server::guest_sessions`). Inside the guest this hidden subcommand
//! serves them, with the same `InVmLocalServices` the host would have used:
//!
//! - **`install-bundle`** reads a [`SessionBundle`] frame on standard input and
//!   writes it to the guest's tmpfs (`<root>/bundle.json`, mode 0600; `root`
//!   defaults to `/run/ah-guest`). Nothing is staged on the host: the host
//!   writes the frame into the SSH session's standard input.
//! - **`serve`** is the persistent runner. It holds the session's state (its
//!   working directory, its AgentHarborFS branch, its recorder, its retained
//!   result) across SSH sessions and host restarts, and listens on a
//!   guest-local Unix socket (`<root>/runner.sock`). `--detach` starts it in
//!   the background and answers once it is serving.
//! - **`call`** proxies one [`GuestRequest`](ah_executor_control_proto::guest::GuestRequest) frame from standard input to the
//!   runner and its [`GuestReply`] frame to standard output. It answers the
//!   version handshake (`GuestRequest::Hello`) itself, so the host can check
//!   the guest's protocol before it hands over any credential.
//!
//! Every subcommand reads exactly one frame and writes exactly one frame
//! ([`ah_executor_control_proto::write_message`]); nothing is ever parsed by a
//! shell.
//!
//! The runner serves one session only: it refuses any request whose
//! [`PullRpcRequest::session_id`](ah_executor_control_proto::PullRpcRequest::session_id) is not its bundle's, or that names none
//! ([`SessionBundle::admits`]). That is a second wall behind the host's
//! router, which never forwards one.
//!
//! The runner never enrolls, holds no SVID and runs no task operation's
//! program. Its recording-upload credential is the bundle's token, renewed
//! by the tokens the host pushes (`GuestRequest::RefreshRecordingToken`).

use std::path::{Path, PathBuf};

use ah_executor_control_proto::PullRpcError;
use ah_executor_control_proto::guest::{GUEST_PROTOCOL_VERSION, GuestReply, SessionBundle};
use anyhow::Result;
use clap::{Args, Subcommand};

/// The default root of the runner's files: the guest's tmpfs.
pub const DEFAULT_GUEST_ROOT: &str = "/run/ah-guest";

/// The default directory of the runner's durable, guest-local state (its
/// recordings and snapshots): the guest's own disk.
pub const DEFAULT_GUEST_STATE_DIR: &str = "/var/lib/ah/guest";

/// The bundle file below the root.
pub const BUNDLE_FILE: &str = "bundle.json";

/// The runner's socket below the root.
pub const SOCKET_FILE: &str = "runner.sock";

/// The runner's pid file below the root.
pub const PID_FILE: &str = "runner.pid";

/// The runner's log below the root.
pub const LOG_FILE: &str = "runner.log";

/// The version of `ah` a guest reports in its handshake.
pub fn ah_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

/// `ah server guest-runner`.
#[derive(Debug, Clone, Args)]
pub struct GuestRunnerArgs {
    #[command(subcommand)]
    pub command: GuestRunnerCommand,
}

/// The runner's subcommands.
#[derive(Debug, Clone, Subcommand)]
pub enum GuestRunnerCommand {
    /// Install the session bundle read from standard input.
    #[command(name = "install-bundle")]
    InstallBundle(GuestRootArgs),
    /// Run the persistent runner.
    Serve(GuestServeArgs),
    /// Proxy one request from standard input to the runner.
    Call(GuestRootArgs),
}

/// Where the runner's files are.
#[derive(Debug, Clone, Args)]
pub struct GuestRootArgs {
    /// The runner's tmpfs directory (the bundle and the socket).
    #[arg(long, env = "AH_GUEST_ROOT", default_value = DEFAULT_GUEST_ROOT)]
    pub root: PathBuf,
}

/// `serve`'s arguments.
#[derive(Debug, Clone, Args)]
pub struct GuestServeArgs {
    #[command(flatten)]
    pub root: GuestRootArgs,
    /// The runner's guest-local state (recordings, snapshots).
    #[arg(long, env = "AH_GUEST_STATE_DIR", default_value = DEFAULT_GUEST_STATE_DIR)]
    pub state_dir: PathBuf,
    /// Start the runner in the background and answer once it serves.
    #[arg(long)]
    pub detach: bool,
}

impl GuestRunnerArgs {
    pub async fn run(self) -> Result<()> {
        #[cfg(unix)]
        {
            match self.command {
                GuestRunnerCommand::InstallBundle(args) => unix::install_bundle(&args.root).await,
                GuestRunnerCommand::Serve(args) => unix::serve(args).await,
                GuestRunnerCommand::Call(args) => unix::call(&args.root).await,
            }
        }
        #[cfg(not(unix))]
        {
            let _ = self;
            anyhow::bail!("the guest runner runs only inside a Unix guest")
        }
    }
}

/// Answer the handshake: this build's protocol and `ah` version. A host that
/// speaks another protocol tears the guest down
/// ([`ah_executor_control_proto::guest::check_protocol`]).
pub fn hello_reply() -> GuestReply {
    GuestReply::Hello {
        protocol: GUEST_PROTOCOL_VERSION,
        ah_version: ah_version(),
    }
}

/// Apply a session's starting-point delta (D10, Batch K2c-2) to the
/// repository at `workspace_path`, inside the guest: `delta` is an
/// `ah_workspace_delta::WorkspaceDelta`, applied through `ah-repo`.
///
/// The runner applies it as the account the host reaches the guest as (its
/// root by default), while the session's agent runs as the workspace's owner
/// (it never runs as root): whatever the delta created or rewrote is handed
/// to the owner of `workspace_path`, so the agent can change it.
///
/// # Errors
///
/// The delta is unreadable, `workspace_path` is not a repository, or a layer
/// does not apply cleanly (`bad_request` for what the host sent, `internal`
/// for what the guest failed at).
pub fn apply_starting_point(
    workspace_path: &Path,
    delta: &serde_json::Value,
) -> Result<(), PullRpcError> {
    let delta: ah_workspace_delta::WorkspaceDelta =
        serde_json::from_value(delta.clone()).map_err(|error| {
            PullRpcError::bad_request(format!("the starting-point delta is unreadable: {error}"))
        })?;
    let repo = ah_repo::VcsRepo::new(workspace_path).map_err(|error| {
        PullRpcError::internal(format!(
            "the guest's workspace '{}' is not a repository: {error}",
            workspace_path.display()
        ))
    })?;
    let applied = ah_workspace_delta::apply_delta(&repo, &delta)
        .map_err(|error| PullRpcError::internal(format!("applying the delta: {error}")))?;
    if !applied.success {
        return Err(PullRpcError::internal(
            "the starting-point delta did not apply cleanly",
        ));
    }
    #[cfg(unix)]
    give_to_workspace_owner(workspace_path).map_err(|error| {
        PullRpcError::internal(format!(
            "handing the delta's files to the workspace's owner: {error}"
        ))
    })?;
    Ok(())
}

/// Hand every entry below `workspace_path` that this process created (owned
/// by its uid, while the workspace is not) to the workspace's owner. Never
/// follows a link.
#[cfg(unix)]
fn give_to_workspace_owner(workspace_path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::MetadataExt as _;
    let owner = std::fs::symlink_metadata(workspace_path)?;
    let me = nix::unistd::geteuid().as_raw();
    // Only root can hand a file to another account; a runner that is not
    // root wrote nothing the owner cannot already change.
    if me != 0 || owner.uid() == me {
        return Ok(());
    }
    fn walk(dir: &Path, me: u32, uid: u32, gid: u32) -> std::io::Result<()> {
        for entry in std::fs::read_dir(dir)? {
            let path = entry?.path();
            let meta = std::fs::symlink_metadata(&path)?;
            if meta.uid() == me {
                std::os::unix::fs::lchown(&path, Some(uid), Some(gid))?;
            }
            if meta.file_type().is_dir() {
                walk(&path, me, uid, gid)?;
            }
        }
        Ok(())
    }
    walk(workspace_path, me, owner.uid(), owner.gid())
}

/// Read the bundle installed below `root`.
pub fn read_bundle(root: &Path) -> Result<SessionBundle, PullRpcError> {
    let raw = std::fs::read(root.join(BUNDLE_FILE)).map_err(|error| {
        PullRpcError::internal(format!(
            "no session bundle is installed in this guest: {error}"
        ))
    })?;
    let bundle: SessionBundle = serde_json::from_slice(&raw).map_err(|error| {
        PullRpcError::internal(format!("the session bundle is unreadable: {error}"))
    })?;
    bundle.validate()?;
    Ok(bundle)
}

#[cfg(unix)]
mod unix {
    use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
    use std::sync::Arc;
    use std::time::Duration;

    use ah_executor_control_proto::guest::{GuestRequest, GuestStatus, check_protocol};
    use ah_executor_control_proto::{PullRpcRequest, read_message, write_message};
    use tokio::net::{UnixListener, UnixStream};
    use tracing::{info, warn};

    use super::*;
    use crate::server::agent_result_retention::{
        AgentResultRetention, RetainingLocalServices, RetentionPolicy,
    };
    use crate::server::recording_credentials::{BundleRecordingCredentials, BundleRecordingSource};

    /// How long `serve --detach` waits for the runner to accept connections.
    const DETACH_READY_TIMEOUT: Duration = Duration::from_secs(20);

    /// Read one frame from standard input.
    async fn read_stdin_frame<T: for<'de> serde::Deserialize<'de>>() -> Result<T, PullRpcError> {
        let mut stdin = tokio::io::stdin();
        read_message(&mut stdin).await.map_err(|error| {
            PullRpcError::bad_request(format!("reading the request frame: {error}"))
        })
    }

    /// Write one reply frame to standard output.
    async fn write_stdout_reply(reply: &GuestReply) -> Result<()> {
        let mut stdout = tokio::io::stdout();
        write_message(&mut stdout, reply).await?;
        Ok(())
    }

    fn ensure_private_dir(dir: &Path) -> Result<(), PullRpcError> {
        std::fs::create_dir_all(dir).map_err(|error| {
            PullRpcError::internal(format!("creating {}: {error}", dir.display()))
        })?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).map_err(|error| {
            PullRpcError::internal(format!("restricting {}: {error}", dir.display()))
        })
    }

    /// Write `bundle` below `root` (mode 0600, through a private temporary
    /// file renamed into place). A bundle for another session is never
    /// replaced: a guest serves one session for its whole life.
    pub(super) fn write_bundle(root: &Path, bundle: &SessionBundle) -> Result<(), PullRpcError> {
        bundle.validate()?;
        ensure_private_dir(root)?;
        if let Ok(existing) = read_bundle(root) {
            if existing.session_id != bundle.session_id {
                return Err(ah_executor_control_proto::guest::guest_session_mismatch(
                    format!(
                        "this guest already serves session '{}'; it never takes another",
                        existing.session_id
                    ),
                ));
            }
        }
        let encoded = serde_json::to_vec(bundle)
            .map_err(|error| PullRpcError::internal(format!("encoding the bundle: {error}")))?;
        let staging = root.join(format!(".{BUNDLE_FILE}.{}", std::process::id()));
        let _ = std::fs::remove_file(&staging);
        {
            use std::io::Write as _;
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&staging)
                .map_err(|error| PullRpcError::internal(format!("writing the bundle: {error}")))?;
            file.write_all(&encoded)
                .and_then(|()| file.sync_all())
                .map_err(|error| PullRpcError::internal(format!("writing the bundle: {error}")))?;
        }
        std::fs::rename(&staging, root.join(BUNDLE_FILE))
            .map_err(|error| PullRpcError::internal(format!("installing the bundle: {error}")))
    }

    pub(super) async fn install_bundle(root: &Path) -> Result<()> {
        let reply = match read_stdin_frame::<SessionBundle>().await {
            Ok(bundle) => match write_bundle(root, &bundle) {
                Ok(()) => GuestReply::Ack,
                Err(refused) => GuestReply::Refused(refused),
            },
            Err(refused) => GuestReply::Refused(refused),
        };
        write_stdout_reply(&reply).await
    }

    async fn runner_answers(socket: &Path) -> bool {
        UnixStream::connect(socket).await.is_ok()
    }

    pub(super) async fn serve(args: GuestServeArgs) -> Result<()> {
        let root = args.root.root.clone();
        let socket = root.join(SOCKET_FILE);
        if args.detach {
            let reply = detach(&args, &socket).await;
            return write_stdout_reply(&reply).await;
        }
        let bundle = read_bundle(&root).map_err(|error| anyhow::anyhow!(error.message))?;
        let runner = Arc::new(GuestRunner::new(&root, &args.state_dir, bundle)?);
        if runner_answers(&socket).await {
            info!(
                component = "guest-runner",
                "a runner already serves this guest"
            );
            return Ok(());
        }
        let _ = std::fs::remove_file(&socket);
        let listener = UnixListener::bind(&socket).map_err(|error| {
            anyhow::anyhow!("binding the runner's socket {}: {error}", socket.display())
        })?;
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))?;
        std::fs::write(root.join(PID_FILE), std::process::id().to_string())?;
        info!(
            component = "guest-runner",
            session_id = %runner.bundle.session_id,
            "serving the session's guest"
        );
        let shutdown = Arc::new(tokio::sync::Notify::new());
        loop {
            tokio::select! {
                accepted = listener.accept() => {
                    let (stream, _) = match accepted {
                        Ok(accepted) => accepted,
                        Err(error) => {
                            warn!(component = "guest-runner", %error, "accept failed");
                            continue;
                        }
                    };
                    let runner = runner.clone();
                    let shutdown = shutdown.clone();
                    tokio::spawn(async move {
                        runner.serve_stream(stream, &shutdown).await;
                    });
                }
                () = shutdown.notified() => {
                    info!(component = "guest-runner", "the host asked the runner to stop");
                    let _ = std::fs::remove_file(&socket);
                    let _ = std::fs::remove_file(root.join(PID_FILE));
                    // Give the Ack's writer a moment to flush.
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    // Exit now: returning would wait for the runtime's
                    // blocking tasks (an agent's recorder), and a runner the
                    // host told to stop must not outlive the request.
                    std::process::exit(0);
                }
            }
        }
    }

    /// Start `serve` in the background, in a process group of its own, and
    /// answer once it accepts connections.
    async fn detach(args: &GuestServeArgs, socket: &Path) -> GuestReply {
        if runner_answers(socket).await {
            return GuestReply::Ack;
        }
        if let Err(refused) = read_bundle(&args.root.root) {
            return GuestReply::Refused(refused);
        }
        let exe = match std::env::current_exe() {
            Ok(exe) => exe,
            Err(error) => {
                return GuestReply::Refused(PullRpcError::internal(format!(
                    "locating the runner binary: {error}"
                )));
            }
        };
        let mut command = std::process::Command::new(exe);
        command
            .args(["server", "guest-runner", "serve", "--root"])
            .arg(&args.root.root)
            .arg("--state-dir")
            .arg(&args.state_dir)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(match runner_log(&args.root.root) {
                Some(file) => std::process::Stdio::from(file),
                None => std::process::Stdio::null(),
            });
        {
            use std::os::unix::process::CommandExt as _;
            command.process_group(0);
        }
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(error) => {
                return GuestReply::Refused(PullRpcError::internal(format!(
                    "starting the runner: {error}"
                )));
            }
        };
        let deadline = tokio::time::Instant::now() + DETACH_READY_TIMEOUT;
        loop {
            if runner_answers(socket).await {
                // Reap the child in the background when it ends.
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
                return GuestReply::Ack;
            }
            if let Ok(Some(status)) = child.try_wait() {
                let said = std::fs::read_to_string(args.root.root.join(LOG_FILE))
                    .map(|log| {
                        log.chars()
                            .rev()
                            .take(2048)
                            .collect::<Vec<_>>()
                            .into_iter()
                            .rev()
                            .collect::<String>()
                    })
                    .unwrap_or_default();
                return GuestReply::Refused(PullRpcError::internal(format!(
                    "the runner exited before serving ({status}): {}",
                    said.trim()
                )));
            }
            if tokio::time::Instant::now() >= deadline {
                let _ = child.kill();
                return GuestReply::Refused(PullRpcError::internal(
                    "the runner did not start serving in time",
                ));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// The runner's own log below its root (truncated at each start, so it
    /// stays bounded by one run's output): where a runner that cannot start
    /// says why.
    fn runner_log(root: &Path) -> Option<std::fs::File> {
        std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(root.join(LOG_FILE))
            .ok()
    }

    pub(super) async fn call(root: &Path) -> Result<()> {
        let request = match read_stdin_frame::<GuestRequest>().await {
            Ok(request) => request,
            Err(refused) => return write_stdout_reply(&GuestReply::Refused(refused)).await,
        };
        let reply = match &request {
            GuestRequest::Hello { .. } => hello_reply(),
            GuestRequest::ApplyStartingPoint {
                workspace_path,
                delta,
            } => match super::apply_starting_point(Path::new(workspace_path), delta) {
                Ok(()) => GuestReply::Ack,
                Err(refused) => GuestReply::Refused(refused),
            },
            _ => match UnixStream::connect(root.join(SOCKET_FILE)).await {
                Ok(mut stream) => match exchange(&mut stream, &request).await {
                    Ok(reply) => reply,
                    Err(error) => GuestReply::Refused(PullRpcError::internal(format!(
                        "the runner did not answer: {error}"
                    ))),
                },
                Err(_) => match request {
                    GuestRequest::Status => GuestReply::Status(GuestStatus {
                        session_id: read_bundle(root).ok().map(|bundle| bundle.session_id),
                        serving: false,
                        recording_token_expires_at: None,
                    }),
                    GuestRequest::Shutdown => GuestReply::Ack,
                    _ => GuestReply::Refused(PullRpcError::internal(
                        "the guest runner is not serving",
                    )),
                },
            },
        };
        write_stdout_reply(&reply).await
    }

    async fn exchange(stream: &mut UnixStream, request: &GuestRequest) -> Result<GuestReply> {
        write_message(stream, request).await?;
        Ok(read_message(stream).await?)
    }

    /// The persistent runner's state.
    struct GuestRunner {
        root: PathBuf,
        bundle: SessionBundle,
        recording: Arc<BundleRecordingCredentials>,
        services: RetainingLocalServices,
    }

    impl GuestRunner {
        fn new(root: &Path, state_dir: &Path, bundle: SessionBundle) -> Result<Self> {
            std::fs::create_dir_all(state_dir)?;
            let recordings = state_dir.join("recordings");
            std::fs::create_dir_all(&recordings)?;
            // The session's recording lives on the guest's own disk, never
            // where a host daemon would keep it.
            crate::server::in_vm_local_services::set_recordings_root_override(recordings.clone());
            if let Some(extras) = bundle.extras_bundle_base64.as_deref() {
                std::env::set_var(crate::agent::extensions_remote::EXTRAS_BUNDLE_ENV, extras);
            }
            let policy = crate::server::executor_workspace::production_policy(None);
            let workspace = Arc::new(
                crate::server::executor_workspace::ExecutorWorkspaceState::new(policy)
                    .with_snapshot_root(state_dir.join("snapshots"))
                    .with_recordings_root(recordings),
            );
            workspace.protect(root.to_path_buf());
            workspace.protect(state_dir.to_path_buf());
            let recording =
                BundleRecordingCredentials::new(&bundle.session_id, bundle.recording_token.clone());
            let mut inner = crate::server::in_vm_local_services::InVmLocalServices::new()
                .with_vm_id(bundle.session_id.clone())
                .with_recording_credentials(BundleRecordingSource(recording.clone()))
                .with_workspace_state(workspace);
            if let Some(url) = bundle.server_url.clone() {
                inner = inner.with_server_url(url);
            }
            let services = RetainingLocalServices::new(
                Arc::new(inner),
                Arc::new(AgentResultRetention::new(RetentionPolicy::default())),
            );
            Ok(Self {
                root: root.to_path_buf(),
                bundle,
                recording,
                services,
            })
        }

        async fn serve_stream(&self, mut stream: UnixStream, shutdown: &tokio::sync::Notify) {
            let request: GuestRequest = match read_message(&mut stream).await {
                Ok(request) => request,
                Err(error) => {
                    warn!(component = "guest-runner", %error, "unreadable request frame");
                    return;
                }
            };
            let stop = matches!(request, GuestRequest::Shutdown);
            let reply = self.handle(request).await;
            if let Err(error) = write_message(&mut stream, &reply).await {
                warn!(component = "guest-runner", %error, "could not write the reply");
            }
            if stop {
                shutdown.notify_one();
            }
        }

        async fn handle(&self, request: GuestRequest) -> GuestReply {
            match request {
                GuestRequest::Hello { protocol } => match check_protocol(protocol) {
                    Ok(()) => hello_reply(),
                    Err(refused) => GuestReply::Refused(refused),
                },
                GuestRequest::Rpc(request) => match self.admit(*request) {
                    Ok(request) => GuestReply::Rpc(
                        crate::server::pull_rpc_dispatcher::dispatch(&self.services, request).await,
                    ),
                    Err(refused) => GuestReply::Refused(refused),
                },
                GuestRequest::RefreshRecordingToken(token) => {
                    self.recording.refresh(token.clone());
                    // The pushed token outlives a runner restart.
                    let mut bundle = self.bundle.clone();
                    bundle.recording_token = Some(token);
                    match write_bundle(&self.root, &bundle) {
                        Ok(()) => GuestReply::Ack,
                        Err(refused) => GuestReply::Refused(refused),
                    }
                }
                GuestRequest::Status => GuestReply::Status(GuestStatus {
                    session_id: Some(self.bundle.session_id.clone()),
                    serving: true,
                    recording_token_expires_at: self.recording.expires_at(),
                }),
                GuestRequest::Shutdown => GuestReply::Ack,
                GuestRequest::ApplyStartingPoint {
                    workspace_path,
                    delta,
                } => match super::apply_starting_point(Path::new(&workspace_path), &delta) {
                    Ok(()) => GuestReply::Ack,
                    Err(refused) => GuestReply::Refused(refused),
                },
            }
        }

        /// The session check, and the bundle's credentials put back into an
        /// `ExecuteAgent` (the host forwards it without them).
        fn admit(&self, request: PullRpcRequest) -> Result<PullRpcRequest, PullRpcError> {
            self.bundle.admits(&request)?;
            Ok(match request {
                PullRpcRequest::ExecuteAgent {
                    credential_reference: Some(_),
                    ..
                }
                | PullRpcRequest::ExecuteAgent {
                    credential_projection: Some(_),
                    ..
                } => {
                    return Err(PullRpcError::credentials_refused(
                        "a guest is never sent a credential reference or projection; the host \
                         redeems them and the bundle carries the result",
                    ));
                }
                PullRpcRequest::ExecuteAgent {
                    session_id,
                    agent,
                    prompt,
                    cwd,
                    model,
                    acp_agent_cmd,
                    non_interactive,
                    fs_snapshots,
                    credential_files: _,
                    credential_env: _,
                    credential_reference: None,
                    credential_projection: None,
                    output_files,
                    prompt_snapshot,
                    session_deadline_unix,
                } => PullRpcRequest::ExecuteAgent {
                    session_id,
                    agent,
                    prompt,
                    cwd,
                    model,
                    acp_agent_cmd,
                    non_interactive,
                    fs_snapshots,
                    credential_files: self.bundle.credential_files.clone(),
                    credential_env: self.bundle.credential_env.clone(),
                    credential_reference: None,
                    credential_projection: None,
                    output_files,
                    prompt_snapshot,
                    session_deadline_unix,
                },
                other => other,
            })
        }
    }
}
