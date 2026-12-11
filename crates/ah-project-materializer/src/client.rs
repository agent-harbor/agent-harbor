// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Invoking a materializer: one process per request, argv run directly.
//!
//! The executable is started with its descriptor's argv as given — never
//! through a shell, so an argument with shell metacharacters reaches the
//! materializer verbatim (`specs/Workspace-Repositories.md` §"Project
//! materializer protocol": "Invoke argv directly, never through a shell").
//! The request goes to stdin, the response is read from stdout, and stderr is
//! kept for diagnostics.
//!
//! The pure operations (`describe`, `plan`) run with no network and a
//! read-only filesystem: on Linux in a [`sandbox_core::SessionSandbox`] whose
//! only writable path is an empty scratch directory, which must still be empty
//! afterwards. `resolve` and `materialize` run confined too
//! ([`Confinement::Fetch`]): in the session sandbox with only the cache, or
//! only the staging directory, writable, the network only with
//! `network.fetch` and then in a network namespace of their own whose only
//! way out is the client's [`EgressGuard`], which refuses link-local and
//! cloud instance-metadata destinations (see [`crate::egress`]), and the
//! credential broker's socket as the only source of credentials. Unconfined
//! ([`Confinement::Direct`]), as WA2 ran them, they
//! are plain child processes in their own process group, started in the
//! preparer-owned cache or the staging directory. Either way a timeout, a
//! cancellation or the materializer's exit kills everything it started.

use crate::egress::EgressGuard;
use crate::error::{ProjectMaterializerError as Error, Result};
use crate::protocol::{Operation, PROTOCOL_VERSION, Request, SUPPORTED_PROTOCOL_VERSIONS};
use crate::registry::ProjectMaterializerDescriptor;
use crate::schema;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Notify;

/// How a pure operation is isolated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Isolation {
    /// In the platform sandbox: no network, read-only filesystem.
    Sandbox,
    /// As a plain process (no sandbox on this platform, or the caller chose
    /// to fall back); only writes to the scratch directory are detected.
    Unconfined,
}

impl Isolation {
    /// Lowercase name for reports.
    pub fn as_str(self) -> &'static str {
        match self {
            Isolation::Sandbox => "sandbox",
            Isolation::Unconfined => "unconfined",
        }
    }
}

/// Where and how one invocation runs.
#[derive(Clone, Debug)]
pub enum Confinement {
    /// A pure operation: started in `scratch` (an empty directory), which
    /// must be empty again afterwards; sandboxed per `isolation`.
    Pure {
        /// Empty working directory, the only writable path in the sandbox.
        scratch: PathBuf,
        /// The isolation to use.
        isolation: Isolation,
    },
    /// An operation that may use the network and write, run as a plain
    /// process (unconfined, as WA2 ran it): started in `cwd`.
    Direct {
        /// Working directory (the cache, or the staging directory).
        cwd: PathBuf,
    },
    /// A fetching operation (`resolve`, `materialize`) confined to the
    /// session sandbox. See [`FetchSandbox`].
    Fetch(FetchSandbox),
}

/// The sandbox a confined `resolve` or `materialize` runs in
/// (`specs/Workspace-Repositories.md` §"Isolation of each operation").
#[derive(Clone, Debug)]
pub struct FetchSandbox {
    /// The only writable path, also the working directory and `HOME`: the
    /// materializer's cache for `resolve`, the staging directory for
    /// `materialize`.
    pub writable: PathBuf,
    /// Host paths readable besides the system defaults and the program's
    /// directory: the cache (for `materialize`), the workspace source, the
    /// local remotes the caller trusts. None may lie below `/tmp` or
    /// `/dev/shm`, which the sandbox replaces with private mounts.
    pub readable: Vec<PathBuf>,
    /// Reach the network (`network.fetch` granted) through the client's
    /// [`EgressGuard`] and nothing else; otherwise the sandbox has a private
    /// network with only loopback. Either way the sandbox has a network
    /// namespace of its own, never the host's, which reaches link-local and
    /// cloud instance-metadata addresses: with the network that namespace's
    /// only way out is the guard's port on the host loopback, so the fetch's
    /// HTTP(S) connections go through the guard, which keeps them from those
    /// addresses, and a program that ignores the proxy configuration it is
    /// given reaches nothing. A namespace that cannot be set up (no `ip`,
    /// `slirp4netns` or `nft`, say) fails the operation before the
    /// materializer starts.
    pub network: bool,
    /// Extra environment (the credential broker's Git configuration).
    pub env: Vec<(String, String)>,
    /// Directories of sockets the operation connects to (the credential
    /// broker's), reachable read-only.
    pub endpoint_dirs: Vec<PathBuf>,
}

/// Cancels an in-flight invocation and reports when its process started.
///
/// Cancelling kills the materializer's whole process group; the operation then
/// fails with [`Error::Cancelled`].
#[derive(Clone, Debug, Default)]
pub struct CancelToken {
    inner: Arc<CancelInner>,
}

#[derive(Debug, Default)]
struct CancelInner {
    cancelled: AtomicBool,
    kill_on_spawn: AtomicBool,
    cancel_notify: Notify,
    spawned_pid: AtomicU32,
    spawn_notify: Notify,
}

impl CancelToken {
    /// A fresh token.
    pub fn new() -> Self {
        Self::default()
    }

    /// A token that cancels as soon as the materializer process has started:
    /// a deterministic kill of a running materializer, whatever it got to.
    pub fn kill_on_spawn() -> Self {
        let token = Self::default();
        token.inner.kill_on_spawn.store(true, Ordering::SeqCst);
        token
    }

    /// Request cancellation.
    pub fn cancel(&self) {
        self.inner.cancelled.store(true, Ordering::SeqCst);
        self.inner.cancel_notify.notify_waiters();
    }

    /// Whether cancellation was requested.
    pub fn is_cancelled(&self) -> bool {
        self.inner.cancelled.load(Ordering::SeqCst)
    }

    /// Wait until cancellation is requested.
    pub async fn cancelled(&self) {
        loop {
            let notified = self.inner.cancel_notify.notified();
            if self.is_cancelled() {
                return;
            }
            notified.await;
        }
    }

    /// Wait until a materializer process started under this token, and
    /// return its PID.
    pub async fn spawned(&self) -> u32 {
        loop {
            let notified = self.inner.spawn_notify.notified();
            let pid = self.inner.spawned_pid.load(Ordering::SeqCst);
            if pid != 0 {
                return pid;
            }
            notified.await;
        }
    }

    fn mark_spawned(&self, pid: u32) {
        self.inner.spawned_pid.store(pid.max(1), Ordering::SeqCst);
        self.inner.spawn_notify.notify_waiters();
        if self.inner.kill_on_spawn.load(Ordering::SeqCst) {
            self.cancel();
        }
    }
}

/// Time limits per operation.
#[derive(Clone, Copy, Debug)]
pub struct Timeouts {
    /// `describe` and `plan`.
    pub pure: Duration,
    /// `resolve` and `materialize`.
    pub fetch: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            pure: Duration::from_secs(120),
            fetch: Duration::from_secs(60 * 60),
        }
    }
}

/// What a process printed and how it ended.
#[derive(Clone, Debug)]
pub struct RawOutput {
    /// Exit code, if it exited normally.
    pub code: Option<i32>,
    /// Human description of the status.
    pub status: String,
    /// stdout bytes.
    pub stdout: Vec<u8>,
    /// stderr bytes.
    pub stderr: Vec<u8>,
    /// The isolation the process ran under.
    pub isolation: Option<Isolation>,
}

impl RawOutput {
    /// stderr as text, truncated for diagnostics.
    pub fn stderr_excerpt(&self) -> String {
        let text = String::from_utf8_lossy(&self.stderr);
        let text = text.trim();
        if text.len() > 4000 {
            let mut cut = text.len() - 4000;
            while !text.is_char_boundary(cut) {
                cut += 1;
            }
            format!("…{}", &text[cut..])
        } else {
            text.to_string()
        }
    }
}

/// A successful invocation's result with the isolation it ran under.
#[derive(Clone, Debug)]
pub struct Invoked<R> {
    /// The typed result.
    pub result: R,
    /// The isolation of a pure operation; `None` for a direct one.
    pub isolation: Option<Isolation>,
}

/// A client for one registered materializer.
#[derive(Clone, Debug)]
pub struct ProjectMaterializerClient {
    descriptor: ProjectMaterializerDescriptor,
    program: PathBuf,
    timeouts: Timeouts,
    egress: EgressGuard,
}

impl ProjectMaterializerClient {
    /// A client for `descriptor`. Refuses a descriptor for a protocol version
    /// this client does not speak (typed), and an executable that cannot be
    /// found, before anything runs.
    pub fn new(descriptor: ProjectMaterializerDescriptor) -> Result<Self> {
        if !SUPPORTED_PROTOCOL_VERSIONS.contains(&descriptor.protocol_version) {
            return Err(Error::UnsupportedProtocolVersion {
                context: format!("declared by materializer {}", descriptor.id),
                found: descriptor.protocol_version.to_string(),
                supported: SUPPORTED_PROTOCOL_VERSIONS.to_vec(),
            });
        }
        let first = descriptor.argv.first().cloned().unwrap_or_default();
        let program = resolve_program(&first).ok_or_else(|| Error::Spawn {
            program: first.clone(),
            message: "not found (an absolute path, or a program on PATH)".to_string(),
        })?;
        Ok(Self {
            descriptor,
            program,
            timeouts: Timeouts::default(),
            egress: EgressGuard::new(),
        })
    }

    /// Use other time limits.
    pub fn with_timeouts(mut self, timeouts: Timeouts) -> Self {
        self.timeouts = timeouts;
        self
    }

    /// Send a confined fetch's network connections through `egress` (its
    /// resolver and connector) instead of the default guard, which resolves
    /// through the system and connects directly.
    pub fn with_egress(mut self, egress: EgressGuard) -> Self {
        self.egress = egress;
        self
    }

    /// The guard a confined fetch with the network goes through; its
    /// [`EgressGuard::refusals`] are the connections it refused.
    pub fn egress(&self) -> &EgressGuard {
        &self.egress
    }

    /// The descriptor.
    pub fn descriptor(&self) -> &ProjectMaterializerDescriptor {
        &self.descriptor
    }

    /// The resolved executable.
    pub fn program(&self) -> &Path {
        &self.program
    }

    /// Build the request document for `operation`.
    pub fn request<P: Serialize>(&self, operation: Operation, params: &P) -> Value {
        let request = Request {
            protocol_version: PROTOCOL_VERSION,
            operation,
            config: self.descriptor.config.clone(),
            params,
        };
        serde_json::to_value(&request).expect("protocol requests serialize")
    }

    /// Invoke `operation` and return its typed result. The request is checked
    /// against the published schema before it is sent, and the response
    /// before it is believed.
    pub async fn invoke<P: Serialize, R: DeserializeOwned>(
        &self,
        operation: Operation,
        params: &P,
        confinement: &Confinement,
        cancel: Option<&CancelToken>,
    ) -> Result<Invoked<R>> {
        let request = self.request(operation, params);
        if let Err(errors) = schema::validate(
            schema::Definition::Message(operation, schema::Direction::Request),
            &request,
        ) {
            return Err(Error::MalformedResponse {
                operation,
                reason: format!(
                    "the request this client built violates the schema: {}",
                    errors.join("; ")
                ),
            });
        }
        let raw = self.invoke_raw(operation, &request, confinement, cancel).await?;
        let isolation = raw.isolation;
        let result = interpret(operation, &raw)?;
        Ok(Invoked { result, isolation })
    }

    /// Send `request` as is and return the raw output. Used by the
    /// conformance suite to send requests a well-behaved client never would
    /// (another protocol version).
    pub async fn invoke_raw(
        &self,
        operation: Operation,
        request: &Value,
        confinement: &Confinement,
        cancel: Option<&CancelToken>,
    ) -> Result<RawOutput> {
        let bytes = serde_json::to_vec(request).expect("JSON values serialize");
        match confinement {
            Confinement::Pure { scratch, isolation } => {
                let raw = match isolation {
                    Isolation::Sandbox => {
                        run_sandboxed(
                            &self.program,
                            &self.descriptor.argv[1..],
                            &bytes,
                            scratch,
                            operation,
                            self.timeouts.pure,
                        )
                        .await?
                    }
                    Isolation::Unconfined => {
                        let mut raw = self
                            .run_direct(operation, &bytes, scratch, self.timeouts.pure, cancel)
                            .await?;
                        raw.isolation = Some(Isolation::Unconfined);
                        raw
                    }
                };
                let created = list_entries(scratch)?;
                if !created.is_empty() {
                    return Err(Error::NotPure { operation, created });
                }
                Ok(raw)
            }
            Confinement::Direct { cwd } => {
                self.run_direct(operation, &bytes, cwd, self.timeouts.fetch, cancel).await
            }
            Confinement::Fetch(sandbox) => {
                run_fetch_sandboxed(
                    &self.program,
                    &self.descriptor.argv[1..],
                    &bytes,
                    sandbox,
                    operation,
                    self.timeouts.fetch,
                    cancel,
                    &self.egress,
                )
                .await
            }
        }
    }

    async fn run_direct(
        &self,
        operation: Operation,
        request: &[u8],
        cwd: &Path,
        timeout: Duration,
        cancel: Option<&CancelToken>,
    ) -> Result<RawOutput> {
        let mut command = tokio::process::Command::new(&self.program);
        command
            .args(&self.descriptor.argv[1..])
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        // Its own process group, so a kill reaches the Git processes it starts.
        #[cfg(unix)]
        command.process_group(0);
        let mut child = command.spawn().map_err(|error| Error::Spawn {
            program: self.program.display().to_string(),
            message: error.to_string(),
        })?;
        let pid = child.id().unwrap_or(0);
        if let Some(cancel) = cancel {
            cancel.mark_spawned(pid);
        }

        let mut stdin = child.stdin.take().expect("stdin is piped");
        let request = request.to_vec();
        let writer = tokio::spawn(async move {
            // A materializer that exits without reading its request is judged
            // by its response, not by a broken pipe here.
            let _ = stdin.write_all(&request).await;
            let _ = stdin.shutdown().await;
        });
        let mut stdout = child.stdout.take().expect("stdout is piped");
        let mut stderr = child.stderr.take().expect("stderr is piped");
        let out_reader = tokio::spawn(async move {
            let mut buffer = Vec::new();
            let _ = stdout.read_to_end(&mut buffer).await;
            buffer
        });
        let err_reader = tokio::spawn(async move {
            let mut buffer = Vec::new();
            let _ = stderr.read_to_end(&mut buffer).await;
            buffer
        });

        let never = CancelToken::new();
        let cancel_wait = cancel.unwrap_or(&never);
        enum Ended {
            Exited(std::io::Result<std::process::ExitStatus>),
            TimedOut,
            Cancelled,
        }
        let ended = tokio::select! {
            status = child.wait() => Ended::Exited(status),
            _ = tokio::time::sleep(timeout) => Ended::TimedOut,
            _ = cancel_wait.cancelled() => Ended::Cancelled,
        };
        let status = match ended {
            Ended::Exited(status) => status.map_err(|error| Error::Spawn {
                program: self.program.display().to_string(),
                message: format!("waiting for it failed: {error}"),
            })?,
            Ended::TimedOut | Ended::Cancelled => {
                kill_group(pid);
                let _ = child.kill().await;
                writer.abort();
                out_reader.abort();
                err_reader.abort();
                return Err(if matches!(ended, Ended::TimedOut) {
                    Error::Timeout {
                        operation,
                        after: timeout,
                    }
                } else {
                    Error::Cancelled { operation }
                });
            }
        };
        // The operation is over when the materializer exits: whatever it left
        // running in its process group is killed, so nothing keeps writing to
        // the staging directory after it is verified, or holds the output
        // pipes open. (The group outlives its leader while a member remains,
        // so its ID cannot have been reused by then.)
        kill_group(pid);
        // A cancellation that raced with a normal exit still counts: the
        // caller must not publish what it asked to stop.
        if cancel.is_some_and(CancelToken::is_cancelled) {
            return Err(Error::Cancelled { operation });
        }
        let _ = writer.await;
        let stdout = out_reader.await.unwrap_or_default();
        let stderr = err_reader.await.unwrap_or_default();
        Ok(RawOutput {
            code: status.code(),
            status: status.to_string(),
            stdout,
            stderr,
            isolation: None,
        })
    }
}

/// Turn a raw output into the operation's typed result, or the typed error
/// it carries.
pub fn interpret<R: DeserializeOwned>(operation: Operation, raw: &RawOutput) -> Result<R> {
    let document = parse_response(operation, raw)?;
    if let Some(error) = document.get("error") {
        let error: crate::protocol::ProtocolError =
            serde_json::from_value(error.clone()).map_err(|e| Error::MalformedResponse {
                operation,
                reason: format!("malformed error object: {e}"),
            })?;
        if error.code == crate::protocol::ErrorCode::UnsupportedProtocolVersion {
            return Err(Error::UnsupportedProtocolVersion {
                context: format!("the materializer refused {operation}: {}", error.message),
                found: PROTOCOL_VERSION.to_string(),
                supported: error.supported_versions.unwrap_or_default(),
            });
        }
        return Err(Error::Refused { operation, error });
    }
    if raw.code != Some(0) {
        return Err(Error::Exited {
            operation,
            status: raw.status.clone(),
            stderr: raw.stderr_excerpt(),
        });
    }
    let result = document.get("result").cloned().unwrap_or(Value::Null);
    serde_json::from_value(result).map_err(|error| Error::MalformedResponse {
        operation,
        reason: format!("the result does not match the protocol types: {error}"),
    })
}

/// Parse and check a response document: valid JSON, our protocol version, the
/// operation answered, and the published schema.
pub fn parse_response(operation: Operation, raw: &RawOutput) -> Result<Value> {
    let text = String::from_utf8_lossy(&raw.stdout);
    let document: Value = match serde_json::from_str(text.trim()) {
        Ok(document) => document,
        Err(error) => {
            return Err(if raw.code == Some(0) {
                Error::MalformedResponse {
                    operation,
                    reason: format!("stdout is not one JSON document: {error}"),
                }
            } else {
                Error::Exited {
                    operation,
                    status: raw.status.clone(),
                    stderr: raw.stderr_excerpt(),
                }
            });
        }
    };
    match document.get("protocol_version") {
        Some(Value::Number(n)) if n.as_u64() == Some(u64::from(PROTOCOL_VERSION)) => {}
        Some(other) => {
            return Err(Error::UnsupportedProtocolVersion {
                context: format!("carried by the {operation} response"),
                found: other.to_string(),
                supported: SUPPORTED_PROTOCOL_VERSIONS.to_vec(),
            });
        }
        None => {
            return Err(Error::MalformedResponse {
                operation,
                reason: "the response has no protocol_version".to_string(),
            });
        }
    }
    if document.get("result").is_some() {
        let answered = document.get("operation").and_then(Value::as_str);
        if answered != Some(operation.as_str()) {
            return Err(Error::MalformedResponse {
                operation,
                reason: format!("the response answers {answered:?}, not {operation}"),
            });
        }
    }
    schema::validate_response(operation, &document)
        .map_err(|errors| Error::SchemaViolation { operation, errors })?;
    Ok(document)
}

/// Resolve argv\[0\]: a path with a separator is taken as is (canonicalized),
/// a bare name is looked up on `PATH`.
pub fn resolve_program(program: &str) -> Option<PathBuf> {
    if program.is_empty() {
        return None;
    }
    let path = Path::new(program);
    if path.components().count() > 1 || path.is_absolute() {
        return dunce::canonicalize(path).ok().filter(|p| p.is_file());
    }
    let search = std::env::var_os("PATH")?;
    std::env::split_paths(&search)
        .map(|dir| dir.join(program))
        .find(|candidate| candidate.is_file())
        .and_then(|found| dunce::canonicalize(found).ok())
}

/// Names of the entries of `dir` (sorted).
fn list_entries(dir: &Path) -> Result<Vec<String>> {
    let entries = std::fs::read_dir(dir).map_err(|e| Error::io("cannot list", dir, e))?;
    let mut names: Vec<String> = entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    Ok(names)
}

#[cfg(unix)]
fn kill_group(pid: u32) {
    if pid > 1 {
        // SAFETY: kill(2) on the process group this client created for its
        // child (`process_group(0)` makes the group ID the child's PID).
        unsafe {
            libc::kill(-(pid as libc::pid_t), libc::SIGKILL);
        }
    }
}

#[cfg(not(unix))]
fn kill_group(_pid: u32) {}

/// Run `program args` in the Linux session sandbox: isolated network (only
/// `localhost` resolves), read-only host view, `scratch` the only writable
/// path, the request on stdin from a file outside the sandbox.
#[cfg(target_os = "linux")]
async fn run_sandboxed(
    program: &Path,
    args: &[String],
    request: &[u8],
    scratch: &Path,
    operation: Operation,
    timeout: Duration,
) -> Result<RawOutput> {
    use sandbox_core::{SessionCommand, SessionNetwork, SessionSandbox, SessionSandboxConfig};
    let sandbox_error = |message: String| Error::Sandbox { operation, message };

    let mut readable = sandbox_core::default_readable_paths();
    if let Some(dir) = program.parent() {
        if !readable.iter().any(|path| dir.starts_with(path)) {
            readable.push(dir.to_path_buf());
        }
    }
    let config = SessionSandboxConfig {
        writable_paths: vec![scratch.to_path_buf()],
        readable_paths: readable,
        hidden_paths: Vec::new(),
        network: SessionNetwork::Isolated {
            resolvable_hosts: Vec::new(),
        },
    };
    let sandbox = SessionSandbox::new(config).map_err(|e| sandbox_error(e.to_string()))?;

    // The request travels as a file the sandbox cannot see; only its
    // descriptor crosses, as stdin.
    let request_file = request_file(request).map_err(sandbox_error)?;

    let mut argv = vec![program.display().to_string()];
    argv.extend(args.iter().cloned());
    let mut command = SessionCommand::new(argv)
        .current_dir(scratch)
        .env("HOME", scratch.display().to_string());
    if let Some(path) = std::env::var_os("PATH") {
        command = command.env("PATH", path.to_string_lossy().into_owned());
    }
    let output = sandbox
        .run_with_stdin(&command, request_file, Some(timeout))
        .await
        .map_err(|e| sandbox_error(e.to_string()))?;
    if output.timed_out {
        return Err(Error::Timeout {
            operation,
            after: timeout,
        });
    }
    Ok(RawOutput {
        code: output.code(),
        status: output.status.to_string(),
        stdout: output.stdout,
        stderr: output.stderr,
        isolation: Some(Isolation::Sandbox),
    })
}

/// The paths the sandbox replaces with private mounts: a readable host path
/// below one of them would silently be invisible, so it is refused.
pub const SANDBOX_PRIVATE_DIRS: &[&str] = &["/tmp", "/dev/shm"];

/// Run a fetching operation in the Linux session sandbox: `writable` the only
/// writable path (and the working directory and `HOME`), the system defaults,
/// the program's directory and `readable` visible read-only, the request on
/// stdin from a file the sandbox cannot see. A cancellation drops the
/// sandboxed child, which kills the sandbox (its PID namespace takes every
/// process the materializer started); so does the materializer's own exit.
///
/// The sandbox has a network namespace of its own ([`fetch_network`]). With
/// `network`, `egress` runs for the length of the operation, that namespace's
/// only way out is the guard's port, and the materializer's Git and
/// libcurl-based tools are pointed at it, so their connections — a
/// redirect's and a submodule's included — are refused when they would reach
/// a link-local or instance-metadata address ([`crate::egress`]), and a
/// program that ignores that configuration and connects by itself reaches
/// nothing. A namespace that cannot be set up fails the operation before the
/// materializer starts; it never falls back to the host's network.
#[cfg(target_os = "linux")]
#[allow(clippy::too_many_arguments)] // one call site; each is a distinct input
async fn run_fetch_sandboxed(
    program: &Path,
    args: &[String],
    request: &[u8],
    spec: &FetchSandbox,
    operation: Operation,
    timeout: Duration,
    cancel: Option<&CancelToken>,
    egress: &EgressGuard,
) -> Result<RawOutput> {
    use sandbox_core::{SessionCommand, SessionSandbox, SessionSandboxConfig};
    let sandbox_error = |message: String| Error::Sandbox { operation, message };

    let (writable, readable) = fetch_paths(program, spec).map_err(sandbox_error)?;
    // Started before the sandbox, whose network admits its port, and dropped
    // when this returns (after the sandbox is gone, or on a cancellation),
    // which ends every connection it relays.
    let guarded = if spec.network {
        let guarded = egress
            .start()
            .await
            .map_err(|e| sandbox_error(format!("cannot start the egress guard: {e}")))?;
        let port = guarded.address().port();
        Some(guarded.reached_at(guard_address_in_sandbox(port)))
    } else {
        None
    };
    let config = SessionSandboxConfig {
        writable_paths: vec![writable.clone()],
        readable_paths: readable,
        hidden_paths: Vec::new(),
        network: fetch_network(guarded.as_ref().map(|guarded| guarded.address().port())),
    };
    let sandbox = SessionSandbox::new(config)
        .and_then(|sandbox| sandbox.with_endpoint_dirs(spec.endpoint_dirs.clone()))
        .map_err(|e| sandbox_error(e.to_string()))?;
    let request_file = request_file(request).map_err(sandbox_error)?;
    let mut environment = spec.env.clone();
    if let Some(guarded) = &guarded {
        environment.extend(guarded.environment());
        crate::credentials::append_git_config(&mut environment, &guarded.git_config()).map_err(
            |e| sandbox_error(format!("cannot point the fetch at the egress guard: {e}")),
        )?;
    }

    let mut argv = vec![program.display().to_string()];
    argv.extend(args.iter().cloned());
    let home = writable.display().to_string();
    let mut command = SessionCommand::new(argv)
        .current_dir(&writable)
        .env("HOME", home)
        // Git reads no configuration but what is passed here: not the
        // system's, not a global one (the caller's would name its
        // credential helpers and URL rewrites), and it never prompts.
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0");
    if let Some(path) = std::env::var_os("PATH") {
        command = command.env("PATH", path.to_string_lossy().into_owned());
    }
    for (key, value) in environment {
        command = command.env(key, value);
    }
    let child = sandbox
        .process_manager(&command)
        .map_err(|e| sandbox_error(e.to_string()))?
        .spawn_captured_with_stdin(request_file)
        .await
        .map_err(|e| sandbox_error(e.to_string()))?;
    if let Some(cancel) = cancel {
        cancel.mark_spawned(child.id());
    }
    let never = CancelToken::new();
    let cancel_wait = cancel.unwrap_or(&never);
    let output = tokio::select! {
        output = child.wait_with_output_timeout(timeout) => {
            output.map_err(|e| sandbox_error(e.to_string()))?
        }
        // Dropping the wait future drops the child, which kills the sandbox.
        _ = cancel_wait.cancelled() => return Err(Error::Cancelled { operation }),
    };
    if output.timed_out {
        return Err(Error::Timeout {
            operation,
            after: timeout,
        });
    }
    if cancel.is_some_and(CancelToken::is_cancelled) {
        return Err(Error::Cancelled { operation });
    }
    Ok(RawOutput {
        code: output.code(),
        status: output.status.to_string(),
        stdout: output.stdout,
        stderr: output.stderr,
        isolation: Some(Isolation::Sandbox),
    })
}

/// The writable directory (canonical) and the readable paths of a fetch's
/// sandbox: the system defaults, the program's directory and the spec's
/// readable paths, none below a directory the sandbox makes private to it.
#[cfg(target_os = "linux")]
fn fetch_paths(
    program: &Path,
    spec: &FetchSandbox,
) -> std::result::Result<(PathBuf, Vec<PathBuf>), String> {
    let mut readable = sandbox_core::default_readable_paths();
    let mut extra: Vec<PathBuf> = program.parent().map(Path::to_path_buf).into_iter().collect();
    extra.extend(spec.readable.iter().cloned());
    for path in extra {
        let path = dunce::canonicalize(&path).unwrap_or(path);
        if let Some(private) =
            SANDBOX_PRIVATE_DIRS.iter().find(|dir| path.starts_with(Path::new(dir)))
        {
            return Err(format!(
                "{} cannot be made readable in the sandbox: {private} is private to it",
                path.display()
            ));
        }
        if !readable.iter().any(|known| path.starts_with(known)) {
            readable.push(path);
        }
    }
    // A readable path inside another is redundant, and one inside the
    // writable path is refused by the sandbox; keep the outermost.
    readable.sort();
    readable.dedup_by(|later, earlier| later.starts_with(&*earlier));
    let writable = dunce::canonicalize(&spec.writable)
        .map_err(|e| format!("{}: {e}", spec.writable.display()))?;
    readable.retain(|path| !path.starts_with(&writable));
    Ok((writable, readable))
}

/// The network of a fetch's sandbox, given the port its egress guard
/// listens on (on the host loopback) when the fetch has the network: a
/// namespace of its own whose only way out is that port; without the
/// network, one with only loopback. Never the host's network namespace,
/// which reaches link-local and instance-metadata addresses whatever the
/// fetch's tools are told about the guard.
#[cfg(target_os = "linux")]
fn fetch_network(guard_port: Option<u16>) -> sandbox_core::SessionNetwork {
    match guard_port {
        Some(port) => sandbox_core::SessionNetwork::HostLoopbackPorts { ports: vec![port] },
        None => sandbox_core::SessionNetwork::Isolated {
            resolvable_hosts: Vec::new(),
        },
    }
}

/// Where a fetch in its own network namespace reaches its egress guard,
/// listening on the host loopback at `port`: the address at which the
/// namespace's uplink forwards to the host's `127.0.0.1`
/// ([`sandbox_core::SLIRP_HOST_ADDR`]).
#[cfg(target_os = "linux")]
fn guard_address_in_sandbox(port: u16) -> std::net::SocketAddr {
    std::net::SocketAddr::from((sandbox_core::SLIRP_HOST_ADDR, port))
}

#[cfg(not(target_os = "linux"))]
#[allow(clippy::too_many_arguments)] // the Linux signature
async fn run_fetch_sandboxed(
    _program: &Path,
    _args: &[String],
    _request: &[u8],
    _spec: &FetchSandbox,
    operation: Operation,
    _timeout: Duration,
    _cancel: Option<&CancelToken>,
    _egress: &EgressGuard,
) -> Result<RawOutput> {
    Err(Error::Sandbox {
        operation,
        message: "no sandbox for materializer operations on this platform".to_string(),
    })
}

/// The request as an unlinked file positioned at its start: only its
/// descriptor crosses into the sandbox, as stdin.
#[cfg(target_os = "linux")]
fn request_file(request: &[u8]) -> std::result::Result<std::fs::File, String> {
    use std::io::{Seek, Write};
    let mut file = tempfile::tempfile().map_err(|e| format!("request file: {e}"))?;
    file.write_all(request)
        .and_then(|()| file.flush())
        .and_then(|()| file.seek(std::io::SeekFrom::Start(0)).map(|_| ()))
        .map_err(|e| format!("request file: {e}"))?;
    Ok(file)
}

#[cfg(not(target_os = "linux"))]
async fn run_sandboxed(
    _program: &Path,
    _args: &[String],
    _request: &[u8],
    _scratch: &Path,
    operation: Operation,
    _timeout: Duration,
) -> Result<RawOutput> {
    Err(Error::Sandbox {
        operation,
        message: "no sandbox for materializer operations on this platform".to_string(),
    })
}

/// The isolation pure operations get by default here: the sandbox on Linux,
/// none elsewhere.
pub fn default_isolation() -> Isolation {
    if cfg!(target_os = "linux") {
        Isolation::Sandbox
    } else {
        Isolation::Unconfined
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    /// A readable path below `/tmp` would be invisible in the sandbox (its
    /// `/tmp` is private), so a confined fetch refuses it before anything
    /// runs rather than failing obscurely inside.
    #[tokio::test]
    async fn a_readable_path_below_tmp_is_refused() {
        let writable = tempfile::tempdir().expect("writable");
        let spec = FetchSandbox {
            writable: writable.path().to_path_buf(),
            readable: vec![PathBuf::from("/tmp/remotes")],
            network: false,
            env: Vec::new(),
            endpoint_dirs: Vec::new(),
        };
        let error = run_fetch_sandboxed(
            Path::new("/bin/sh"),
            &[],
            b"{}",
            &spec,
            Operation::Resolve,
            Duration::from_secs(5),
            None,
            &EgressGuard::new(),
        )
        .await
        .expect_err("refused");
        assert!(
            matches!(&error, Error::Sandbox { message, .. } if message.contains("/tmp is private")),
            "{error}"
        );
    }

    /// A fetch granted the network is planned into a network namespace of
    /// its own whose only way out is its guard's port, which the fetch's
    /// tools are pointed at where the namespace reaches the host loopback;
    /// without the network, into one with only loopback. Never into the
    /// host's network namespace. (The plan only: the namespaces themselves
    /// run in `tests/metadata_block_e2e.rs`, `netns_*`.)
    #[tokio::test]
    async fn netns_a_fetch_is_planned_into_a_namespace_whose_only_way_out_is_the_guard() {
        use sandbox_core::{SessionCommand, SessionNetwork, SessionSandbox, SessionSandboxConfig};
        use std::net::IpAddr;

        let guarded = EgressGuard::new().start().await.expect("the guard starts");
        let port = guarded.address().port();
        let guarded = guarded.reached_at(guard_address_in_sandbox(port));
        let url = format!("socks5h://{}:{port}", sandbox_core::SLIRP_HOST_ADDR);
        assert_eq!(guarded.proxy_url(), url);
        let environment = guarded.environment();
        let proxies: Vec<&(String, String)> = environment
            .iter()
            .filter(|(name, _)| !name.eq_ignore_ascii_case("no_proxy"))
            .collect();
        assert!(
            !proxies.is_empty() && proxies.iter().all(|(_, value)| *value == url),
            "{proxies:?}"
        );
        assert!(guarded.git_config().contains(&("http.proxy", url.clone())));

        assert_eq!(
            fetch_network(Some(port)),
            SessionNetwork::HostLoopbackPorts { ports: vec![port] }
        );
        assert_eq!(
            fetch_network(None),
            SessionNetwork::Isolated {
                resolvable_hosts: Vec::new()
            }
        );

        // The plan as the sandbox launches it: its own namespace, an uplink
        // whose deny-by-default firewall admits the host address alone,
        // narrowed to the guard's port.
        let writable = tempfile::tempdir().expect("writable");
        let sandbox = SessionSandbox::new(SessionSandboxConfig {
            writable_paths: vec![writable.path().to_path_buf()],
            readable_paths: sandbox_core::default_readable_paths(),
            hidden_paths: Vec::new(),
            network: fetch_network(Some(port)),
        })
        .expect("a valid sandbox");
        let manager = sandbox.process_manager(&SessionCommand::new(["true"])).expect("manager");
        assert!(manager.namespace_config().is_some_and(|ns| ns.net_ns));
        assert!(manager.config().net_isolation && manager.config().allow_internet);
        assert_eq!(
            manager.config().egress_allowlist_ips,
            vec![IpAddr::V4(sandbox_core::SLIRP_HOST_ADDR)]
        );
        assert_eq!(manager.host_loopback_ports(), &[port]);
        // No DNS leaves either: the guard resolves the fetch's host names.
        assert!(!manager.admits_resolver_egress());
    }

    /// Whether this host can create the sandbox's namespaces; records a
    /// tracked skip when it cannot (as the WA2 and WA5 end-to-end tests do).
    fn sandbox_available() -> bool {
        use std::os::unix::process::CommandExt as _;
        let flags = libc::CLONE_NEWUSER
            | libc::CLONE_NEWNS
            | libc::CLONE_NEWPID
            | libc::CLONE_NEWNET
            | libc::CLONE_NEWUTS
            | libc::CLONE_NEWIPC;
        let mut probe = std::process::Command::new("sh");
        probe.args(["-c", "exit 0"]);
        // SAFETY: only the unshare(2) syscall runs in the forked child
        // before exec.
        unsafe {
            probe.pre_exec(move || {
                if libc::unshare(flags) == 0 {
                    Ok(())
                } else {
                    Err(std::io::Error::last_os_error())
                }
            });
        }
        match probe.status() {
            Ok(status) if status.success() => true,
            other => {
                let reason = format!("host cannot create unprivileged user namespaces: {other:?}");
                ci_skip_tracker::record_skipped_test(
                    &ci_skip_tracker::current_test_name(),
                    &reason,
                );
                false
            }
        }
    }

    /// Whether `PATH` holds what a networked fetch's namespace is built with
    /// (`ip`, `slirp4netns`, `nft`); records a tracked skip when it does not,
    /// since such a fetch then refuses to run (fails closed).
    fn network_helpers_available() -> bool {
        use std::os::unix::fs::PermissionsExt as _;
        let search = std::env::var_os("PATH").unwrap_or_default();
        let missing: Vec<&str> = ["ip", "slirp4netns", "nft"]
            .into_iter()
            .filter(|name| {
                !std::env::split_paths(&search).any(|dir| {
                    std::fs::metadata(dir.join(name))
                        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
                })
            })
            .collect();
        if missing.is_empty() {
            return true;
        }
        let reason = format!(
            "{} not on PATH: a fetch granted the network runs in a network namespace built \
             with them",
            missing.join(", ")
        );
        ci_skip_tracker::record_skipped_test(&ci_skip_tracker::current_test_name(), &reason);
        false
    }

    /// A confined fetch granted the network reaches it only through the
    /// metadata guard. The materializer here is a script that runs the
    /// sandbox's own Git, configured by nothing but what the client passes
    /// (with Git configuration of its own, as the credential broker passes
    /// it, which must survive the guard's being added to it): an ordinary
    /// fetch works (the control), while a fetch of a host that
    /// resolves to `169.254.169.254`, and a redirect to one, are refused, and
    /// the stand-in metadata service is never asked.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_networked_fetch_cannot_reach_the_metadata_service() {
        use crate::egress::test_support::{
            METADATA_CANARY, REPOSITORY_COMMIT, RoutingConnector, TableResolver, TestHttpServer,
        };
        use crate::egress::{EgressConnector, blocked_destination};
        use crate::registry::DescriptorOrigin;
        use std::io::Write as _;

        if !sandbox_available() || !network_helpers_available() {
            return;
        }
        let server = TestHttpServer::start().await;
        let connector = Arc::new(RoutingConnector::to(server.address));
        let guard = EgressGuard::new()
            .with_resolver(Arc::new(TableResolver::standard()))
            .with_connector(Arc::clone(&connector) as Arc<dyn EgressConnector>);
        let script = r#"
echo "broker: $(git config user.name)"
for case in control=http://public.test/repo.git \
            metadata=http://metadata6.test/latest/meta-data/ \
            redirect=http://public.test/redirect.git; do
  name=${case%%=*}
  url=${case#*=}
  if out=$(git -c http.followRedirects=true ls-remote "$url" 2>&1); then
    echo "$name: ok: $out"
  else
    echo "$name: failed: $out"
  fi
done
"#;
        let descriptor = ProjectMaterializerDescriptor {
            id: "metadata-probe".to_string(),
            argv: vec!["/bin/sh".to_string(), "-c".to_string(), script.to_string()],
            protocol_version: PROTOCOL_VERSION,
            config: None,
            required_capabilities: Vec::new(),
            origin: DescriptorOrigin::Builtin,
        };
        let client = ProjectMaterializerClient::new(descriptor)
            .expect("client")
            .with_egress(guard.clone());
        let writable = tempfile::tempdir().expect("writable");
        let spec = FetchSandbox {
            writable: writable.path().to_path_buf(),
            readable: Vec::new(),
            network: true,
            // Git configuration as the credential broker passes it: the
            // guard's entries are added to it, not over it.
            env: crate::credentials::git_config_environment(&[(
                "user.name",
                "broker-entry".to_string(),
            )]),
            endpoint_dirs: Vec::new(),
        };

        let raw = client
            .invoke_raw(
                Operation::Resolve,
                &serde_json::json!({}),
                &Confinement::Fetch(spec),
                None,
            )
            .await
            .expect("the sandboxed probe runs");

        let stdout = String::from_utf8_lossy(&raw.stdout).into_owned();
        let log_path = std::env::temp_dir().join(format!(
            "ah-project-materializer-metadata-{}.log",
            std::process::id()
        ));
        if let Ok(mut log) = std::fs::File::create(&log_path) {
            let _ = writeln!(
                log,
                "status: {}\nstdout:\n{stdout}\nstderr:\n{}\nrefusals: {:?}\nattempts: {:?}\nrequests: {:?}",
                raw.status,
                raw.stderr_excerpt(),
                guard.refusals(),
                connector.attempts(),
                server.requests()
            );
        }
        let log = log_path.display();
        let line = |name: &str| {
            stdout
                .lines()
                .find(|line| line.starts_with(&format!("{name}: ")))
                .unwrap_or_default()
                .to_string()
        };
        assert_eq!(
            line("broker"),
            "broker: broker-entry",
            "the broker's Git configuration was lost (log: {log})"
        );
        assert!(
            line("control").starts_with("control: ok:")
                && line("control").contains(REPOSITORY_COMMIT),
            "the control fetch failed (log: {log})"
        );
        assert!(
            line("metadata").starts_with("metadata: failed:"),
            "log: {log}"
        );
        assert!(
            line("redirect").starts_with("redirect: failed:"),
            "log: {log}"
        );
        assert!(
            !stdout.contains(METADATA_CANARY),
            "the metadata service answered (log: {log})"
        );
        assert!(
            !server.requests().iter().any(|request| request.contains("/latest/meta-data/")),
            "log: {log}"
        );
        assert!(
            connector
                .attempts()
                .iter()
                .all(|attempt| blocked_destination(attempt.ip()).is_none()),
            "log: {log}"
        );
        // The direct fetch names `metadata6.test` (`fd00:ec2::254`), the
        // redirect `metadata.test` (`169.254.169.254`): each was refused by
        // the guard, and nothing else was.
        let refused: std::collections::BTreeSet<String> =
            guard.refusals().iter().map(|r| r.destination.clone()).collect();
        assert_eq!(
            refused,
            ["metadata.test:80", "metadata6.test:80"]
                .map(String::from)
                .into_iter()
                .collect(),
            "the direct fetch and the redirect are refused by the guard (log: {log})"
        );
        let _ = std::fs::remove_file(&log_path);
    }
}
