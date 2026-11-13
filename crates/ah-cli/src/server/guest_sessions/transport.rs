// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! How a managed host reaches a session's guest (Batch K2c-1,
//! `specs/Executor-Enrollment.md` §3.1.1, D2): one fixed `ah server
//! guest-runner …` command per exchange, one frame on its standard input, one
//! frame back on its standard output.
//!
//! - [`SshGuestTransport`] runs it over SSH into the guest, through a
//!   hardened, host-key-pinned target ([`ah_remote_exec::PinnedSshTarget`]):
//!   no configuration file, no forwarding, the key minted for this guest
//!   alone, a ControlMaster of its own. The session bundle is written into the
//!   SSH session's standard input; no copy of it is ever staged on the host.
//! - [`LocalProcessGuestTransport`] runs it as a local process confined to a
//!   private directory by its environment. It is a test double for the fake
//!   guest ([`super::provisioner::FakeGuestProvisioner`]) and is never selected
//!   by configuration.

use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use ah_executor_control_proto::guest::{GuestReply, GuestRequest, SessionBundle};
use ah_executor_control_proto::{PullRpcError, read_message};
use async_trait::async_trait;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

/// How long one non-launch exchange with a guest may take.
pub const GUEST_CALL_TIMEOUT: Duration = Duration::from_secs(300);

/// The remote program a guest runs its runner as (the `ah` baked into the
/// guest image, K2d).
pub const GUEST_AH_PROGRAM: &str = "ah";

/// Why an exchange with a guest failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum GuestTransportError {
    /// The guest could not be reached or did not answer (the SSH session
    /// failed, timed out, or closed without a reply). The request may have
    /// run; a launch is resumed with `AwaitAgentResult`, never re-sent.
    #[error("the session's guest is unreachable: {0}")]
    Unreachable(String),
    /// The guest answered something that is not a reply frame.
    #[error("the session's guest answered an unreadable reply: {0}")]
    Protocol(String),
}

impl GuestTransportError {
    /// The pull-RPC error a caller reports for it.
    pub fn into_pull_rpc_error(self) -> PullRpcError {
        PullRpcError::internal(self.to_string())
    }
}

/// One exchange channel to one session's guest.
#[async_trait]
pub trait GuestTransport: Send + Sync {
    /// Send `request` to the guest's runner and read its reply.
    async fn call(
        &self,
        request: &GuestRequest,
        timeout: Duration,
    ) -> Result<GuestReply, GuestTransportError>;

    /// Install the session bundle in the guest (`install-bundle`), straight
    /// from memory into the exchange's standard input.
    async fn install_bundle(
        &self,
        bundle: &SessionBundle,
    ) -> Result<GuestReply, GuestTransportError>;

    /// Start the guest's persistent runner (`serve --detach`).
    async fn start_runner(&self) -> Result<GuestReply, GuestTransportError>;

    /// Release what the transport holds on the host (its ControlMaster).
    async fn close(&self) {}
}

/// Encode one frame into memory (the 4-byte little-endian length and the JSON body of
/// [`ah_executor_control_proto::write_message`]).
pub fn encode_frame<T: serde::Serialize>(frame: &T) -> Result<Vec<u8>, GuestTransportError> {
    let body = serde_json::to_vec(frame)
        .map_err(|error| GuestTransportError::Protocol(format!("encoding the frame: {error}")))?;
    if body.len() > ah_executor_control_proto::MAX_MESSAGE_BYTES {
        return Err(GuestTransportError::Protocol(format!(
            "the frame is {} bytes, above the {} byte limit",
            body.len(),
            ah_executor_control_proto::MAX_MESSAGE_BYTES
        )));
    }
    let mut bytes = (body.len() as u32).to_le_bytes().to_vec();
    bytes.extend_from_slice(&body);
    Ok(bytes)
}

/// Decode the reply frame a runner wrote.
async fn decode_reply(stdout: &[u8], stderr: &[u8]) -> Result<GuestReply, GuestTransportError> {
    if stdout.is_empty() {
        return Err(GuestTransportError::Unreachable(format!(
            "no reply (stderr: {})",
            String::from_utf8_lossy(stderr).trim()
        )));
    }
    let mut reader = stdout;
    read_message(&mut reader)
        .await
        .map_err(|error| GuestTransportError::Protocol(error.to_string()))
}

/// The guest runner over SSH (see the module documentation).
#[derive(Debug, Clone)]
pub struct SshGuestTransport {
    target: ah_remote_exec::PinnedSshTarget,
    /// The runner's root and state directory in the guest, when not the
    /// runner's defaults (`/run/ah-guest`, `/var/lib/ah/guest`).
    root: Option<String>,
    state_dir: Option<String>,
    program: String,
}

impl SshGuestTransport {
    /// A transport to `target` that runs the guest image's `ah`.
    pub fn new(target: ah_remote_exec::PinnedSshTarget) -> Self {
        Self {
            target,
            root: None,
            state_dir: None,
            program: GUEST_AH_PROGRAM.to_string(),
        }
    }

    /// Run `program` as the guest's `ah` (a plain absolute path).
    pub fn with_program(mut self, program: impl Into<String>) -> Self {
        self.program = program.into();
        self
    }

    /// Use `root` and `state_dir` in the guest instead of the runner's
    /// defaults.
    pub fn with_runner_dirs(
        mut self,
        root: impl Into<String>,
        state_dir: impl Into<String>,
    ) -> Self {
        self.root = Some(root.into());
        self.state_dir = Some(state_dir.into());
        self
    }

    /// The pinned target.
    pub fn target(&self) -> &ah_remote_exec::PinnedSshTarget {
        &self.target
    }

    /// The remote argv of one runner subcommand.
    pub fn remote_argv(&self, subcommand: &[&str]) -> Vec<String> {
        let mut argv = vec![
            self.program.clone(),
            "server".to_string(),
            "guest-runner".to_string(),
        ];
        argv.extend(subcommand.iter().map(|arg| (*arg).to_string()));
        if let Some(root) = self.root.as_ref() {
            argv.push("--root".to_string());
            argv.push(root.clone());
        }
        if subcommand.first() == Some(&"serve") {
            if let Some(state_dir) = self.state_dir.as_ref() {
                argv.push("--state-dir".to_string());
                argv.push(state_dir.clone());
            }
        }
        argv
    }

    async fn exchange(
        &self,
        subcommand: &[&str],
        frame: Vec<u8>,
        timeout: Duration,
    ) -> Result<GuestReply, GuestTransportError> {
        let argv = self.remote_argv(subcommand);
        let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
        let output = self
            .target
            .exec_stdio(&argv, &frame, timeout)
            .await
            .map_err(|error| GuestTransportError::Unreachable(error.to_string()))?;
        decode_reply(&output.stdout, &output.stderr).await
    }
}

#[async_trait]
impl GuestTransport for SshGuestTransport {
    async fn call(
        &self,
        request: &GuestRequest,
        timeout: Duration,
    ) -> Result<GuestReply, GuestTransportError> {
        self.exchange(&["call"], encode_frame(request)?, timeout).await
    }

    async fn install_bundle(
        &self,
        bundle: &SessionBundle,
    ) -> Result<GuestReply, GuestTransportError> {
        self.exchange(
            &["install-bundle"],
            encode_frame(bundle)?,
            GUEST_CALL_TIMEOUT,
        )
        .await
    }

    async fn start_runner(&self) -> Result<GuestReply, GuestTransportError> {
        let frame = encode_frame(&GuestRequest::Status)?;
        self.exchange(&["serve", "--detach"], frame, GUEST_CALL_TIMEOUT).await
    }

    async fn close(&self) {
        self.target.stop_control_master().await;
    }
}

/// The directories of a local fake guest: every path its processes may
/// write. A test double; see [`LocalProcessGuestTransport`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalGuestLayout {
    pub base: PathBuf,
}

impl LocalGuestLayout {
    /// The layout below `base`.
    pub fn new(base: impl Into<PathBuf>) -> Self {
        Self { base: base.into() }
    }

    /// The runner's root (the guest's "tmpfs").
    pub fn root(&self) -> PathBuf {
        self.base.join("run")
    }

    /// The runner's guest-local state.
    pub fn state_dir(&self) -> PathBuf {
        self.base.join("state").join("guest")
    }

    /// Where the guest's workspaces are.
    pub fn workspaces(&self) -> PathBuf {
        self.base.join("workspace")
    }

    /// Create every directory.
    pub fn create(&self) -> std::io::Result<()> {
        for sub in [
            "run",
            "state",
            "home",
            "tmp",
            "workspace",
            "config",
            "data",
            "cache",
        ] {
            std::fs::create_dir_all(self.base.join(sub))?;
        }
        Ok(())
    }

    /// The environment that confines a guest process to this layout.
    pub fn environment(&self) -> Vec<(&'static str, PathBuf)> {
        vec![
            ("HOME", self.base.join("home")),
            ("TMPDIR", self.base.join("tmp")),
            ("XDG_CONFIG_HOME", self.base.join("config")),
            ("XDG_DATA_HOME", self.base.join("data")),
            ("XDG_STATE_HOME", self.base.join("state")),
            ("XDG_CACHE_HOME", self.base.join("cache")),
            ("AH_EXECUTOR_WORKSPACE_ROOTS", self.workspaces()),
            ("AH_GUEST_ROOT", self.root()),
            ("AH_GUEST_STATE_DIR", self.state_dir()),
        ]
    }
}

/// The guest runner as a local process confined to a [`LocalGuestLayout`]: a
/// test double for a guest VM. Configuration never selects it.
#[derive(Debug, Clone)]
pub struct LocalProcessGuestTransport {
    ah_binary: PathBuf,
    layout: LocalGuestLayout,
}

impl LocalProcessGuestTransport {
    /// Run `ah_binary`'s runner in `layout`.
    pub fn new(ah_binary: impl Into<PathBuf>, layout: LocalGuestLayout) -> Self {
        Self {
            ah_binary: ah_binary.into(),
            layout,
        }
    }

    /// The layout the runner is confined to.
    pub fn layout(&self) -> &LocalGuestLayout {
        &self.layout
    }

    async fn exchange(
        &self,
        subcommand: &[&str],
        frame: Vec<u8>,
        timeout: Duration,
    ) -> Result<GuestReply, GuestTransportError> {
        let mut command = tokio::process::Command::new(&self.ah_binary);
        command.args(["server", "guest-runner"]).args(subcommand);
        for (name, value) in self.layout.environment() {
            command.env(name, value);
        }
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let run = async {
            let mut child = command
                .spawn()
                .map_err(|error| GuestTransportError::Unreachable(error.to_string()))?;
            let mut stdin = child.stdin.take().expect("piped stdin");
            let mut stdout = child.stdout.take().expect("piped stdout");
            let mut stderr = child.stderr.take().expect("piped stderr");
            let writer = async move {
                let _ = stdin.write_all(&frame).await;
                let _ = stdin.shutdown().await;
            };
            let read_out = async {
                let mut buf = Vec::new();
                let _ = stdout.read_to_end(&mut buf).await;
                buf
            };
            let read_err = async {
                let mut buf = Vec::new();
                let _ = stderr.read_to_end(&mut buf).await;
                buf
            };
            let ((), out, err) = tokio::join!(writer, read_out, read_err);
            let _ = child.wait().await;
            decode_reply(&out, &err).await
        };
        tokio::time::timeout(timeout, run)
            .await
            .map_err(|_| GuestTransportError::Unreachable("the exchange timed out".to_string()))?
    }
}

#[async_trait]
impl GuestTransport for LocalProcessGuestTransport {
    async fn call(
        &self,
        request: &GuestRequest,
        timeout: Duration,
    ) -> Result<GuestReply, GuestTransportError> {
        self.exchange(&["call"], encode_frame(request)?, timeout).await
    }

    async fn install_bundle(
        &self,
        bundle: &SessionBundle,
    ) -> Result<GuestReply, GuestTransportError> {
        self.exchange(
            &["install-bundle"],
            encode_frame(bundle)?,
            GUEST_CALL_TIMEOUT,
        )
        .await
    }

    async fn start_runner(&self) -> Result<GuestReply, GuestTransportError> {
        let frame = encode_frame(&GuestRequest::Status)?;
        self.exchange(&["serve", "--detach"], frame, GUEST_CALL_TIMEOUT).await
    }
}
