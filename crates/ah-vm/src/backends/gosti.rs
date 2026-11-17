// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! [`GostiOrchestrator`]: a thin binding to **gosti** (the Nim `vm-harness`
//! VM backend library), over a local subprocess or a remote `vm-harness serve`.
//!
//! # What this is (and is not)
//!
//! This is the Rust side of the campaign decision recorded in
//! `reprobuild-specs/Sovereign-CI-Fleet-And-GOSTI-Substrate.milestones.org`
//! (milestones **GOSTI2** and **AH1**): there is exactly **one** implementation
//! of the VM backends — the Nim `gosti` library — and **no** parallel Rust
//! backend code. `GostiOrchestrator` implements the crate's existing
//! [`VmOrchestrator`](crate::VmOrchestrator) trait by driving gosti's
//! generic-CRUD façade and parsing its stable JSON envelope. It carries **no**
//! backend logic, no guest scripts, and no output-envelope writer of its own:
//! it marshals trait calls into `argv` and unmarshals the JSON reply. The AH
//! spec for this substrate is `specs/VM-Orchestration/VM-Orchestration-Overview.md`
//! ("The gosti substrate"); the wire contract is gosti `docs/design.md` §8.1
//! and §8.6.
//!
//! # Transports
//!
//! The binding speaks the **same argv** over two transports:
//!
//! - **local** — spawn `vm-harness crud <verb> …` as a child process. Its
//!   stdout is exactly one line, the envelope; its exit code is the frozen
//!   code below.
//! - **remote** — `POST /v1/exec` to a `vm-harness serve` daemon with
//!   `{"v":"1","argv":["crud","<verb>",…]}` and `Authorization: Bearer <token>`.
//!   The daemon re-runs the identical CLI and streams chunked NDJSON events:
//!   `log` lines (the worker's merged stdout/stderr) followed by a terminal
//!   `exit` event carrying the same exit code. The envelope is the **last**
//!   `log` line; an `error` event means the daemon itself failed to run the
//!   worker. See gosti `docs/serve.md` ("Protocol v1").
//!
//! # The wire contract (gosti `docs/design.md` §8.1)
//!
//! Every invocation is `vm-harness crud <verb> [<name>] [positionals…]
//! [--flags…]` and yields exactly one JSON object:
//!
//! ```jsonc
//! // success
//! {"ok": true,  "verb": "<verb>", "data": { /* verb-specific */ }}
//! // failure
//! {"ok": false, "verb": "<verb>",
//!  "error": {"code": <int>, "kind": "<kind>", "message": "<text>"}}
//! ```
//!
//! Exit codes are **frozen** and are the authoritative branch (the binding
//! never parses message text): `0` success, `2` bad-args, `3` not-found,
//! `4` backend-unavailable, `5` backend-error, `1` internal.
//!
//! ## Verb → trait-method mapping
//!
//! | `VmOrchestrator` method | crud verb | `argv` after `crud` |
//! |---|---|---|
//! | [`create_vm`](VmOrchestrator::create_vm) | `create_vm` | `create_vm <name> --source-image <image> [--cpus N] [--memory-mb N] [--disk-gb N] [--user-data <path>] [--ssh-user <user>]` |
//! | [`start_vm`](VmOrchestrator::start_vm) | `start_vm` | `start_vm <name>` |
//! | [`stop_vm`](VmOrchestrator::stop_vm) | `stop_vm` | `stop_vm <name> [--force]` |
//! | [`delete_vm`](VmOrchestrator::delete_vm) | `delete_vm` | `delete_vm <name> [--force]` |
//! | [`get_vm`](VmOrchestrator::get_vm) | `get_vm` | `get_vm <name>` |
//! | [`list_vms`](VmOrchestrator::list_vms) | `list_vms` | `list_vms` |
//! | [`exec`](VmOrchestrator::exec) | `exec` | `exec <name> [--env K=V …] [--cwd <dir>] [--run-as <user>] [--timeout <sec>] -- <cmd…>` |
//! | [`copy_to_vm`](VmOrchestrator::copy_to_vm) | `copy_to_vm` | `copy_to_vm <name> <host_src> <guest_dst>` |
//! | [`copy_from_vm`](VmOrchestrator::copy_from_vm) | `copy_from_vm` | `copy_from_vm <name> <guest_src> <host_dst>` |
//! | [`ssh_endpoint`](VmOrchestrator::ssh_endpoint) | `ssh_endpoint` | `ssh_endpoint <name>` |
//! | [`snapshot`](VmOrchestrator::snapshot) | `snapshot` | `snapshot <name> <snap>` |
//! | [`restore_snapshot`](VmOrchestrator::restore_snapshot) | `restore_snapshot` | `restore_snapshot <name> <snap>` |
//! | [`list_snapshots`](VmOrchestrator::list_snapshots) | `list_snapshots` | `list_snapshots <name>` |
//!
//! Every verb additionally carries `--backend <id>` and `--state-dir <dir>`
//! when the binding was configured with them (they always precede the `--`
//! guest-argv separator).
//!
//! ## Exit-code / transport outcome → [`VmError`] mapping
//!
//! | outcome | [`VmError`] |
//! |---|---|
//! | exit 2 bad-args, exit 5 backend-error | [`VmError::OperationFailed`] |
//! | exit 3 not-found | [`VmError::NotFound`] |
//! | exit 4 backend-unavailable | [`VmError::NotAvailable`] |
//! | exit 1 internal, anything unforeseen | [`VmError::Other`] |
//! | local: binary missing | [`VmError::NotAvailable`] |
//! | remote: endpoint unreachable (DNS / connect failed) — nothing ran | [`VmError::NotAvailable`] |
//! | remote: HTTP 401/403 | [`VmError::OperationFailed`] |
//! | remote: HTTP 503 after bounded retries | [`VmError::NotAvailable`] |
//! | remote: `error` event, or the stream ends with no `exit` event | [`VmError::StateUnknown`] |
//!
//! Once a request reached the daemon, a broken stream does not say whether
//! the verb ran; `StateUnknown` tells a reconciler to re-derive state via
//! `get_vm`/`list_vms` instead of acting destructively on a guess.
//!
//! ## Identity model
//!
//! gosti's CRUD identity is the caller's **logical VM name**, not an opaque
//! provider handle. The binding therefore uses the VM name as the trait's
//! [`VmId`]. When [`VmCreateOptions::name`] is `None`, the binding generates a
//! unique name (gosti's `create_vm` requires one).
//!
//! ## Cross-invocation state and concurrency (gosti §8.6)
//!
//! gosti persists each VM in a crud store, so a VM created by one invocation is
//! visible to every later one that resolves the same store. `--state-dir`
//! (from [`GostiOrchestrator::with_state_dir`] / `AH_VM_HARNESS_STATE_DIR`)
//! pins that store; over serve it names a path on the **daemon** host. gosti
//! holds a per-VM lock for each verb and answers "busy" (exit 5) when it
//! cannot take it in time, so the binding **serializes calls per VM name**
//! in-process (the lock table is shared by every clone of one orchestrator).
//!
//! ## Forwarded inputs
//!
//! - [`VmCreateOptions::cloud_init`] — local: `--user-data <path>` (gosti reads
//!   the file). Remote: the binding reads the file on the caller's host and
//!   sends its bytes as the request's `userData`; the daemon materializes them
//!   and appends `--user-data` itself. gosti's **backend-aware** guard answers
//!   `backend-unavailable` (exit 4) on a backend that builds no NoCloud seed,
//!   which propagates as [`VmError::NotAvailable`] — never swallowed.
//! - [`VmCreateOptions::ssh_user`] → `--ssh-user <user>` (accept-advisory).
//! - [`ExecOptions::cwd`] / [`ExecOptions::user`] / [`ExecOptions::timeout`] →
//!   `--cwd <dir>` / `--run-as <user>` / `--timeout <sec>`.
//!
//! ## Contract gaps (fail closed)
//!
//! Rather than silently drop an input, the binding **rejects** what it cannot
//! honor:
//!
//! - [`VmCreateOptions::mounts`] — no gosti backend attaches shares yet.
//! - [`VmOrchestrator::list_images`] — no `list_images` verb; returns
//!   [`VmError::NotAvailable`] rather than a false "no images" success.
//! - `copy_to_vm` / `copy_from_vm` over **serve** — a host path would resolve
//!   on the daemon host, not the caller's; serve has no file-transfer route.
//! - [`SshEndpoint::identity_file`] — the wire `SshEndpoint` carries only an
//!   `auth` **kind**, never a key path or password, so this is always `None`.
//! - Distinct "already exists" — gosti returns bad-args (exit 2) for a
//!   duplicate `create_vm`, so it maps to [`VmError::OperationFailed`], not
//!   [`VmError::AlreadyExists`].

use ah_process_output::ReliableOutput;
use std::collections::HashMap;
use std::fmt;
use std::io::{BufRead, BufReader};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::orchestrator::{
    ExecOptions, ExecResult, SshEndpoint, VmCreateOptions, VmError, VmId, VmInfo, VmOrchestrator,
    VmState,
};
use crate::path_lookup::locate_program;

/// Environment variable overriding the `vm-harness` binary path (local transport).
pub const GOSTI_BINARY_ENV: &str = "AH_VM_HARNESS_BIN";

/// Environment variable selecting the gosti backend id passed as `--backend`.
pub const GOSTI_BACKEND_ENV: &str = "AH_VM_HARNESS_BACKEND";

/// Environment variable selecting the gosti crud store root passed as `--state-dir`.
pub const GOSTI_STATE_DIR_ENV: &str = "AH_VM_HARNESS_STATE_DIR";

/// Environment variable selecting the remote transport: a `vm-harness serve`
/// endpoint given as `host:port` (plain HTTP) or an `http(s)://host:port` URL.
pub const GOSTI_REMOTE_ENV: &str = "AH_VM_HARNESS_REMOTE";

/// Environment variable carrying the remote bearer token.
pub const GOSTI_TOKEN_ENV: &str = "AH_VM_HARNESS_TOKEN";

/// Environment variable naming a file that holds the remote bearer token
/// (takes precedence over [`GOSTI_TOKEN_ENV`]; surrounding whitespace is trimmed).
pub const GOSTI_TOKEN_FILE_ENV: &str = "AH_VM_HARNESS_TOKEN_FILE";

/// Default `vm-harness` binary name (resolved on `$PATH`).
pub const DEFAULT_GOSTI_BINARY: &str = "vm-harness";

/// The serve protocol version the binding speaks (gosti `serve/protocol.nim`).
const SERVE_PROTOCOL_VERSION: &str = "1";

/// How many times a `503 handlers_saturated` answer is retried before the
/// daemon is reported unavailable.
const SERVE_SATURATED_ATTEMPTS: u32 = 5;

/// Upper bound on one `Retry-After` wait, so a misbehaving daemon cannot park
/// the caller for long.
const SERVE_MAX_RETRY_AFTER: Duration = Duration::from_secs(5);

/// Connect timeout for serve requests and for the [`VmOrchestrator::is_available`] probe.
const SERVE_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const SERVE_PROBE_TIMEOUT: Duration = Duration::from_secs(2);

/// A remote `vm-harness serve` endpoint plus its bearer token.
///
/// `Debug` never prints the token: it is an operator credential for the daemon
/// host (gosti `docs/serve.md`, "Auth & network posture").
#[derive(Clone)]
struct RemoteEndpoint {
    /// Normalized base URL, e.g. `http://100.72.0.5:8873` (no trailing `/`).
    base_url: String,
    /// `None` when no token was configured; every call then fails closed.
    token: Option<String>,
}

impl fmt::Debug for RemoteEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RemoteEndpoint")
            .field("base_url", &self.base_url)
            .field("token", &self.token.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

impl RemoteEndpoint {
    fn new(endpoint: &str, token: Option<String>) -> Self {
        let endpoint = endpoint.trim().trim_end_matches('/');
        let base_url = if endpoint.starts_with("http://") || endpoint.starts_with("https://") {
            endpoint.to_owned()
        } else {
            format!("http://{endpoint}")
        };
        Self {
            base_url,
            token: token.filter(|t| !t.is_empty()),
        }
    }

    /// `host:port` of the endpoint, for the TCP reachability probe.
    fn authority(&self) -> Option<String> {
        let (rest, default_port) = if let Some(rest) = self.base_url.strip_prefix("https://") {
            (rest, 443)
        } else {
            (self.base_url.strip_prefix("http://")?, 80)
        };
        let host_port = rest.split('/').next().unwrap_or(rest);
        // A bracketed IPv6 literal (`[::1]:8873`) or `host:port` already has a
        // port when the text after the last ':' follows any ']' and is numeric.
        let has_port = host_port
            .rsplit_once(':')
            .is_some_and(|(head, port)| !head.ends_with('[') && port.parse::<u16>().is_ok());
        if has_port {
            Some(host_port.to_owned())
        } else {
            Some(format!("{host_port}:{default_port}"))
        }
    }
}

/// Where a crud verb runs.
#[derive(Clone, Debug)]
enum Transport {
    /// Spawn this `vm-harness` binary (path or bare name on `$PATH`).
    Local { binary: PathBuf },
    /// Forward to a `vm-harness serve` daemon over `POST /v1/exec`.
    Remote(RemoteEndpoint),
}

/// One finished crud invocation, transport-independent: the frozen exit code
/// and the envelope line (`None` when the transport produced no line).
struct CrudReply {
    code: i32,
    envelope: Option<String>,
}

/// Per-VM-name mutexes, shared by every clone of one orchestrator.
type VmLockTable = Mutex<HashMap<String, Arc<Mutex<()>>>>;

/// A [`VmOrchestrator`] that drives gosti's `vm-harness crud` façade, locally
/// or through a `vm-harness serve` daemon.
///
/// See the [module docs](self) for the wire contract, the verb mapping, and
/// the currently-inexpressible inputs.
#[derive(Clone, Debug)]
pub struct GostiOrchestrator {
    transport: Transport,

    /// Optional gosti backend id forwarded as `--backend <id>`. `None` lets
    /// gosti resolve its own default backend.
    backend: Option<String>,

    /// Optional crud store root forwarded as `--state-dir <dir>` (§8.6).
    state_dir: Option<PathBuf>,

    /// Serializes calls per VM name (see "Cross-invocation state and concurrency").
    vm_locks: Arc<VmLockTable>,
}

impl Default for GostiOrchestrator {
    fn default() -> Self {
        Self::new()
    }
}

fn nonempty_env(name: &str) -> Option<String> {
    std::env::var(name).ok().map(|v| v.trim().to_owned()).filter(|v| !v.is_empty())
}

impl GostiOrchestrator {
    /// Construct a binding from the environment.
    ///
    /// `AH_VM_HARNESS_REMOTE` selects the remote transport (token from
    /// `AH_VM_HARNESS_TOKEN_FILE`, else `AH_VM_HARNESS_TOKEN`); otherwise the
    /// local transport runs `AH_VM_HARNESS_BIN`, falling back to the bare
    /// `vm-harness` name on `$PATH`. `AH_VM_HARNESS_BACKEND` and
    /// `AH_VM_HARNESS_STATE_DIR` apply to both.
    pub fn new() -> Self {
        let transport = match nonempty_env(GOSTI_REMOTE_ENV) {
            Some(endpoint) => Transport::Remote(RemoteEndpoint::new(&endpoint, Self::env_token())),
            None => Transport::Local {
                binary: std::env::var_os(GOSTI_BINARY_ENV)
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
                    .unwrap_or_else(|| PathBuf::from(DEFAULT_GOSTI_BINARY)),
            },
        };
        Self {
            transport,
            backend: nonempty_env(GOSTI_BACKEND_ENV),
            state_dir: nonempty_env(GOSTI_STATE_DIR_ENV).map(PathBuf::from),
            vm_locks: Arc::default(),
        }
    }

    /// The remote token from the environment. An unreadable token file is
    /// reported and leaves the binding token-less (every call then fails
    /// closed) rather than silently falling back to a different credential.
    fn env_token() -> Option<String> {
        if let Some(file) = nonempty_env(GOSTI_TOKEN_FILE_ENV) {
            return match std::fs::read_to_string(&file) {
                Ok(token) => Some(token.trim().to_owned()),
                Err(error) => {
                    tracing::warn!(
                        token_file = %file,
                        %error,
                        "gosti: cannot read {GOSTI_TOKEN_FILE_ENV}; remote calls will fail"
                    );
                    None
                }
            };
        }
        nonempty_env(GOSTI_TOKEN_ENV)
    }

    /// Construct a binding that invokes an explicit `vm-harness` binary path
    /// (local transport). The gosti backend is left to its own default.
    pub fn with_binary(binary: impl Into<PathBuf>) -> Self {
        Self {
            transport: Transport::Local {
                binary: binary.into(),
            },
            backend: None,
            state_dir: None,
            vm_locks: Arc::default(),
        }
    }

    /// Construct a binding that forwards every verb to a `vm-harness serve`
    /// daemon at `endpoint` (`host:port` or an `http(s)://` URL), authenticating
    /// with the bearer `token`.
    pub fn remote(endpoint: &str, token: impl Into<String>) -> Self {
        Self {
            transport: Transport::Remote(RemoteEndpoint::new(endpoint, Some(token.into()))),
            backend: None,
            state_dir: None,
            vm_locks: Arc::default(),
        }
    }

    /// Select the gosti backend id forwarded as `--backend <id>`.
    #[must_use]
    pub fn with_backend(mut self, backend: impl Into<String>) -> Self {
        self.backend = Some(backend.into());
        self
    }

    /// Pin gosti's crud store root, forwarded as `--state-dir <dir>`. Over the
    /// remote transport this is a path on the daemon host.
    #[must_use]
    pub fn with_state_dir(mut self, state_dir: impl Into<PathBuf>) -> Self {
        self.state_dir = Some(state_dir.into());
        self
    }

    /// The `vm-harness` binary this binding spawns, or `None` for the remote transport.
    pub fn binary(&self) -> Option<&Path> {
        match &self.transport {
            Transport::Local { binary } => Some(binary),
            Transport::Remote(_) => None,
        }
    }

    /// The serve base URL this binding forwards to, or `None` for the local transport.
    pub fn remote_endpoint(&self) -> Option<&str> {
        match &self.transport {
            Transport::Local { .. } => None,
            Transport::Remote(remote) => Some(&remote.base_url),
        }
    }

    fn is_remote(&self) -> bool {
        matches!(self.transport, Transport::Remote(_))
    }

    // -----------------------------------------------------------------------
    // Invocation: argv assembly, transports, envelope interpretation
    // -----------------------------------------------------------------------

    /// Run `crud <verb> <args…>` (serialized on `vm` when given) and return
    /// the parsed `data` object on success, or the mapped [`VmError`].
    ///
    /// `user_data` is only ever set on the remote transport: it becomes the
    /// serve request's `userData` bytes.
    fn invoke(
        &self,
        verb: &str,
        vm: Option<&str>,
        args: &[String],
        user_data: Option<String>,
    ) -> Result<Value, VmError> {
        let argv = self.crud_argv(verb, args)?;
        let _serialized = vm.map(|name| self.vm_lock(name));
        let _guard = _serialized
            .as_ref()
            .map(|lock| lock.lock().unwrap_or_else(PoisonError::into_inner));
        let reply = match &self.transport {
            Transport::Local { binary } => self.run_local(binary, &argv)?,
            Transport::Remote(remote) => self.run_remote(remote, verb, &argv, user_data)?,
        };
        self.interpret(verb, reply)
    }

    /// `["crud", verb, --backend…, --state-dir…, args…]`. The global flags go
    /// right after the verb so they always precede an `exec`'s `--`.
    fn crud_argv(&self, verb: &str, args: &[String]) -> Result<Vec<String>, VmError> {
        let mut argv = vec!["crud".to_owned(), verb.to_owned()];
        if let Some(backend) = &self.backend {
            argv.push("--backend".to_owned());
            argv.push(backend.clone());
        }
        if let Some(state_dir) = &self.state_dir {
            argv.push("--state-dir".to_owned());
            argv.push(path_arg(state_dir)?);
        }
        argv.extend(args.iter().cloned());
        Ok(argv)
    }

    /// The mutex serializing calls on one VM name.
    fn vm_lock(&self, name: &str) -> Arc<Mutex<()>> {
        let mut table = self.vm_locks.lock().unwrap_or_else(PoisonError::into_inner);
        Arc::clone(table.entry(name.to_owned()).or_default())
    }

    fn run_local(&self, binary: &Path, argv: &[String]) -> Result<CrudReply, VmError> {
        let output = match Command::new(binary).args(argv).reliable_output() {
            Ok(output) => output,
            // A missing binary is the orchestrator being unavailable, not an
            // I/O fault the caller should treat as a backend error.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(VmError::NotAvailable(self.id()));
            }
            Err(error) => return Err(VmError::Io(error)),
        };
        let Some(code) = output.status.code() else {
            return Err(VmError::Other(format!(
                "gosti crud '{}' terminated by signal (no exit code)",
                argv.get(1).map(String::as_str).unwrap_or_default()
            )));
        };
        let stdout = String::from_utf8_lossy(&output.stdout);
        let envelope = stdout.trim();
        Ok(CrudReply {
            code,
            envelope: (!envelope.is_empty()).then(|| envelope.to_owned()),
        })
    }

    fn run_remote(
        &self,
        remote: &RemoteEndpoint,
        verb: &str,
        argv: &[String],
        user_data: Option<String>,
    ) -> Result<CrudReply, VmError> {
        let Some(token) = remote.token.as_deref() else {
            return Err(VmError::OperationFailed(format!(
                "gosti serve endpoint {} has no bearer token configured \
                 (set {GOSTI_TOKEN_FILE_ENV} or {GOSTI_TOKEN_ENV})",
                remote.base_url
            )));
        };
        let url = format!("{}/v{SERVE_PROTOCOL_VERSION}/exec", remote.base_url);
        let mut body = json!({"v": SERVE_PROTOCOL_VERSION, "argv": argv});
        if let Some(user_data) = user_data {
            body["userData"] = Value::String(user_data);
        }
        let agent = ureq::AgentBuilder::new().timeout_connect(SERVE_CONNECT_TIMEOUT).build();

        let mut attempt = 0;
        let response = loop {
            attempt += 1;
            let result = agent
                .post(&url)
                .set("Authorization", &format!("Bearer {token}"))
                .send_json(body.clone());
            match result {
                Ok(response) => break response,
                Err(ureq::Error::Status(401 | 403, _)) => {
                    return Err(VmError::OperationFailed(format!(
                        "gosti serve at {} rejected the bearer token (credentials rejected)",
                        remote.base_url
                    )));
                }
                Err(ureq::Error::Status(503, response)) => {
                    if attempt >= SERVE_SATURATED_ATTEMPTS {
                        tracing::warn!(
                            endpoint = %remote.base_url,
                            attempts = attempt,
                            "gosti serve stayed saturated (503)"
                        );
                        return Err(VmError::NotAvailable(self.id()));
                    }
                    let wait = response
                        .header("Retry-After")
                        .and_then(|v| v.trim().parse::<u64>().ok())
                        .map(Duration::from_secs)
                        .unwrap_or(Duration::from_secs(1))
                        .min(SERVE_MAX_RETRY_AFTER);
                    std::thread::sleep(wait);
                }
                Err(ureq::Error::Status(code, response)) => {
                    let text = response.into_string().unwrap_or_default();
                    return Err(VmError::Other(format!(
                        "gosti serve at {} answered HTTP {code} for crud '{verb}': {}",
                        remote.base_url,
                        text.trim()
                    )));
                }
                Err(ureq::Error::Transport(transport)) => {
                    return Err(self.map_transport_error(remote, verb, &transport));
                }
            }
        };

        // Stream the NDJSON events. The envelope is the LAST `log` line; the
        // terminal `exit` event carries the frozen exit code.
        let mut last_log: Option<String> = None;
        let reader = BufReader::new(response.into_reader());
        for line in reader.lines() {
            let line = match line {
                Ok(line) => line,
                Err(error) => {
                    return Err(VmError::StateUnknown(format!(
                        "gosti serve stream for crud '{verb}' broke before its exit event: {error}"
                    )));
                }
            };
            if line.trim().is_empty() {
                continue;
            }
            let event: Value = serde_json::from_str(&line).map_err(|error| {
                VmError::StateUnknown(format!(
                    "gosti serve sent a malformed event for crud '{verb}' ({error}): {line}"
                ))
            })?;
            match event.get("type").and_then(Value::as_str) {
                Some("log") => {
                    last_log = event.get("line").and_then(Value::as_str).map(str::to_owned);
                }
                Some("exit") => {
                    let code = event.get("code").and_then(Value::as_i64).ok_or_else(|| {
                        VmError::StateUnknown(format!(
                            "gosti serve exit event for crud '{verb}' has no code: {line}"
                        ))
                    })?;
                    let code = i32::try_from(code).map_err(|_| {
                        VmError::StateUnknown(format!(
                            "gosti serve exit code {code} for crud '{verb}' is out of range"
                        ))
                    })?;
                    return Ok(CrudReply {
                        code,
                        envelope: last_log.map(|l| l.trim().to_owned()),
                    });
                }
                Some("error") => {
                    let message = event.get("message").and_then(Value::as_str).unwrap_or("");
                    return Err(VmError::StateUnknown(format!(
                        "gosti serve could not complete crud '{verb}': {message}"
                    )));
                }
                // Unknown event types are forward-compatible noise.
                _ => {}
            }
        }
        Err(VmError::StateUnknown(format!(
            "gosti serve stream for crud '{verb}' ended without an exit event"
        )))
    }

    /// A transport failure before any response. Unreachable (DNS / connect)
    /// means nothing ran; anything later leaves the outcome unknown.
    fn map_transport_error(
        &self,
        remote: &RemoteEndpoint,
        verb: &str,
        transport: &ureq::Transport,
    ) -> VmError {
        match transport.kind() {
            ureq::ErrorKind::Dns | ureq::ErrorKind::ConnectionFailed => {
                tracing::debug!(endpoint = %remote.base_url, error = %transport, "gosti serve unreachable");
                VmError::NotAvailable(self.id())
            }
            ureq::ErrorKind::InvalidUrl | ureq::ErrorKind::UnknownScheme => {
                VmError::OperationFailed(format!(
                    "invalid gosti serve endpoint {}: {transport}",
                    remote.base_url
                ))
            }
            _ => VmError::StateUnknown(format!(
                "gosti serve request for crud '{verb}' failed mid-flight: {transport}"
            )),
        }
    }

    /// Turn a finished invocation into the `data` object or a [`VmError`].
    fn interpret(&self, verb: &str, reply: CrudReply) -> Result<Value, VmError> {
        let raw = reply.envelope.as_deref().unwrap_or_default();
        let envelope: Option<Value> = serde_json::from_str(raw).ok();
        if reply.code != 0 {
            return Err(self.map_error(verb, reply.code, envelope.as_ref()));
        }
        let envelope = envelope.ok_or_else(|| {
            VmError::Other(format!(
                "gosti crud '{verb}' exited 0 with non-JSON output: {raw}"
            ))
        })?;
        if envelope.get("ok").and_then(Value::as_bool) != Some(true) {
            return Err(VmError::Other(format!(
                "gosti crud '{verb}' exited 0 but envelope is not ok: {raw}"
            )));
        }
        Ok(envelope.get("data").cloned().unwrap_or(Value::Null))
    }

    /// Map a frozen non-zero exit code (and, for its human text only, the
    /// error envelope) to a [`VmError`] variant.
    fn map_error(&self, verb: &str, code: i32, envelope: Option<&Value>) -> VmError {
        let message = envelope
            .and_then(|envelope| envelope.get("error"))
            .and_then(|error| error.get("message"))
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| format!("gosti crud '{verb}' failed (exit {code})"));

        match code {
            // not-found: VM or snapshot did not resolve.
            3 => VmError::NotFound(message),
            // backend-unavailable: the backend cannot run on this host.
            // `NotAvailable` carries a `&'static str`, so the specific human
            // text is logged and the orchestrator id is returned.
            4 => {
                tracing::debug!(verb, %message, "gosti backend unavailable");
                VmError::NotAvailable(self.id())
            }
            // bad-args (2) and backend-error (5) both surface as a failed
            // operation; the envelope message carries the detail.
            2 | 5 => VmError::OperationFailed(message),
            // internal (1) or anything unforeseen.
            _ => VmError::Other(message),
        }
    }

    /// Generate a unique VM name when the caller did not provide one (gosti's
    /// `create_vm` requires a name matching `[A-Za-z0-9][A-Za-z0-9._-]{0,63}`).
    fn generated_name() -> String {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        format!("ah-vm-{}-{nanos}", std::process::id())
    }
}

// ---------------------------------------------------------------------------
// Envelope shape parsers
// ---------------------------------------------------------------------------

fn parse_state(token: &str) -> Result<VmState, VmError> {
    match token {
        "stopped" => Ok(VmState::Stopped),
        "starting" => Ok(VmState::Starting),
        "running" => Ok(VmState::Running),
        "paused" => Ok(VmState::Paused),
        "error" => Ok(VmState::Error),
        other => Err(VmError::Other(format!(
            "gosti reported an unknown vm state '{other}'"
        ))),
    }
}

fn parse_ssh_endpoint(value: &Value) -> Result<SshEndpoint, VmError> {
    let host = value
        .get("host")
        .and_then(Value::as_str)
        .ok_or_else(|| VmError::Other("gosti SshEndpoint is missing 'host'".to_owned()))?
        .to_owned();
    let port = value
        .get("port")
        .and_then(Value::as_u64)
        .ok_or_else(|| VmError::Other("gosti SshEndpoint is missing 'port'".to_owned()))?;
    let port = u16::try_from(port)
        .map_err(|_| VmError::Other(format!("gosti SshEndpoint port {port} is out of range")))?;
    let user = value
        .get("user")
        .and_then(Value::as_str)
        .ok_or_else(|| VmError::Other("gosti SshEndpoint is missing 'user'".to_owned()))?
        .to_owned();
    // The wire `auth` field is only a KIND (none/password/keyfile); the actual
    // key path or password is never carried, so `identity_file` is always None.
    Ok(SshEndpoint {
        host,
        port,
        user,
        identity_file: None,
    })
}

fn parse_vm_info(value: &Value) -> Result<VmInfo, VmError> {
    let name = value
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| VmError::Other("gosti VmInfo is missing 'name'".to_owned()))?
        .to_owned();
    let state = value
        .get("state")
        .and_then(Value::as_str)
        .ok_or_else(|| VmError::Other("gosti VmInfo is missing 'state'".to_owned()))?;
    let state = parse_state(state)?;
    let ssh_endpoint = match value.get("ssh") {
        Some(Value::Null) | None => None,
        Some(ssh) => Some(parse_ssh_endpoint(ssh)?),
    };
    // gosti's VmInfo has no arch/os fields; the CRUD identity is the name, so
    // it doubles as the opaque VmId.
    Ok(VmInfo {
        id: name.clone(),
        name,
        state,
        arch: None,
        os: None,
        ssh_endpoint,
    })
}

/// Fetch a `data.<key>` object, erroring with a stable message when absent.
fn data_field<'a>(data: &'a Value, key: &str, verb: &str) -> Result<&'a Value, VmError> {
    data.get(key)
        .ok_or_else(|| VmError::Other(format!("gosti crud '{verb}' data is missing '{key}'")))
}

// ---------------------------------------------------------------------------
// Argument helpers
// ---------------------------------------------------------------------------

/// The `create_vm` argv plus, on the remote transport, the user-data bytes to
/// send as the serve request's `userData`.
struct CreateRequest {
    args: Vec<String>,
    user_data: Option<String>,
}

impl GostiOrchestrator {
    /// Build the `create_vm` request from create options.
    ///
    /// - `cloud_init` → local: `--user-data <path>` (gosti reads the file).
    ///   Remote: the file is read HERE, on the caller's host, and its bytes
    ///   travel as `userData` (the path would not exist on the daemon host).
    ///   gosti's backend-aware guard answers `backend-unavailable` (exit 4) on
    ///   a backend that builds no NoCloud seed → [`VmError::NotAvailable`].
    /// - `ssh_user` → `--ssh-user <user>` (accept-advisory in gosti).
    ///
    /// It **fails closed** on [`VmCreateOptions::mounts`]: no gosti backend
    /// honors `--mount host:guest` yet, so the binding refuses up front with a
    /// precise message instead of a detail-less `NotAvailable`.
    fn create_request(&self, opts: &VmCreateOptions, name: &str) -> Result<CreateRequest, VmError> {
        if !opts.mounts.is_empty() {
            return Err(VmError::OperationFailed(format!(
                "gosti crud create_vm cannot yet attach host-to-guest mounts \
                 (VmCreateOptions::mounts, {} requested): the `--mount host:guest` \
                 flag parses but no gosti backend honors it, so the binding refuses \
                 rather than create a VM that would silently omit them",
                opts.mounts.len()
            )));
        }

        let mut args = vec![
            name.to_owned(),
            "--source-image".to_owned(),
            opts.image.to_owned(),
        ];
        if let Some(cpus) = opts.cpus {
            args.push("--cpus".to_owned());
            args.push(cpus.to_string());
        }
        if let Some(memory_mb) = opts.memory_mb {
            args.push("--memory-mb".to_owned());
            args.push(memory_mb.to_string());
        }
        if let Some(disk_gb) = opts.disk_gb {
            args.push("--disk-gb".to_owned());
            args.push(disk_gb.to_string());
        }
        let mut user_data = None;
        if let Some(cloud_init) = opts.cloud_init {
            if self.is_remote() {
                let bytes = std::fs::read(cloud_init)?;
                user_data = Some(String::from_utf8(bytes).map_err(|_| {
                    VmError::OperationFailed(format!(
                        "cloud-init user-data {} is not UTF-8; gosti serve carries it as text",
                        cloud_init.display()
                    ))
                })?);
            } else {
                args.push("--user-data".to_owned());
                args.push(path_arg(cloud_init)?);
            }
        }
        if let Some(ssh_user) = opts.ssh_user {
            args.push("--ssh-user".to_owned());
            args.push(ssh_user.to_owned());
        }
        Ok(CreateRequest { args, user_data })
    }

    /// Fail closed on host-path copies over serve: the path would resolve on
    /// the daemon host, not the caller's.
    fn ensure_local_copy(&self, verb: &str) -> Result<(), VmError> {
        match &self.transport {
            Transport::Local { .. } => Ok(()),
            Transport::Remote(remote) => Err(VmError::OperationFailed(format!(
                "gosti crud '{verb}' is not supported over serve ({}): its host path \
                 would resolve on the daemon host, and serve has no file-transfer route",
                remote.base_url
            ))),
        }
    }
}

// ---------------------------------------------------------------------------
// Trait implementation
// ---------------------------------------------------------------------------

impl VmOrchestrator for GostiOrchestrator {
    fn id(&self) -> &'static str {
        "gosti"
    }

    fn name(&self) -> &'static str {
        "gosti (vm-harness)"
    }

    fn supported_platforms(&self) -> &'static [&'static str] {
        // gosti runs on every host class this campaign owns; the concrete
        // backend it resolves decides per-host usability at runtime.
        &["linux", "macos", "windows"]
    }

    fn is_available(&self) -> bool {
        match &self.transport {
            // An absolute/relative path is usable when it points at a file; a
            // bare name is usable when it resolves on `$PATH`.
            Transport::Local { binary } => {
                if binary.components().count() > 1 || binary.is_absolute() {
                    binary.is_file()
                } else {
                    binary.to_str().map(|name| locate_program(name).is_some()).unwrap_or(false)
                }
            }
            // A token is configured and the endpoint accepts TCP connections.
            // Deliberately NOT an authenticated `/v1/info`: that probes every
            // hypervisor backend on the daemon and can take seconds.
            Transport::Remote(remote) => {
                remote.token.is_some()
                    && remote
                        .authority()
                        .and_then(|authority| authority.to_socket_addrs().ok())
                        .is_some_and(|mut addrs| {
                            addrs.any(|addr| {
                                TcpStream::connect_timeout(&addr, SERVE_PROBE_TIMEOUT).is_ok()
                            })
                        })
            }
        }
    }

    fn list_images(&self) -> Result<Vec<String>, VmError> {
        // No `list_images` verb exists in the crud contract. Returning an empty
        // Ok would be read as authoritative "no images" by GC callers, so we
        // fail closed until a gosti follow-up adds the verb.
        Err(VmError::NotAvailable(self.id()))
    }

    fn create_vm(&self, opts: &VmCreateOptions) -> Result<VmId, VmError> {
        let name = opts.name.map(str::to_owned).unwrap_or_else(Self::generated_name);
        let request = self.create_request(opts, &name)?;
        let data = self.invoke("create_vm", Some(&name), &request.args, request.user_data)?;
        let vm = data_field(&data, "vm", "create_vm")?;
        Ok(parse_vm_info(vm)?.id)
    }

    fn start_vm(&self, vm: &VmId) -> Result<(), VmError> {
        self.invoke("start_vm", Some(vm), std::slice::from_ref(vm), None)?;
        Ok(())
    }

    fn stop_vm(&self, vm: &VmId, force: bool) -> Result<(), VmError> {
        let mut args = vec![vm.clone()];
        if force {
            args.push("--force".to_owned());
        }
        self.invoke("stop_vm", Some(vm), &args, None)?;
        Ok(())
    }

    fn delete_vm(&self, vm: &VmId, force: bool) -> Result<(), VmError> {
        let mut args = vec![vm.clone()];
        if force {
            args.push("--force".to_owned());
        }
        self.invoke("delete_vm", Some(vm), &args, None)?;
        Ok(())
    }

    fn get_vm(&self, vm: &VmId) -> Result<VmInfo, VmError> {
        let data = self.invoke("get_vm", Some(vm), std::slice::from_ref(vm), None)?;
        parse_vm_info(data_field(&data, "vm", "get_vm")?)
    }

    fn list_vms(&self) -> Result<Vec<VmInfo>, VmError> {
        // gosti takes no lock for list_vms (it reads atomically-replaced records).
        let data = self.invoke("list_vms", None, &[], None)?;
        let vms = data_field(&data, "vms", "list_vms")?;
        let array = vms.as_array().ok_or_else(|| {
            VmError::Other("gosti crud 'list_vms' data.vms is not an array".to_owned())
        })?;
        array.iter().map(parse_vm_info).collect()
    }

    fn exec(&self, vm: &VmId, cmd: &[&str], opts: &ExecOptions) -> Result<ExecResult, VmError> {
        let mut args = vec![vm.clone()];
        // `--env K=V` for each entry.
        for (key, value) in &opts.env {
            args.push("--env".to_owned());
            args.push(format!("{key}={value}"));
        }
        // gosti realises these as a portable, backend-agnostic guest-side argv
        // wrap. They must precede the `--` so gosti parses them as crud flags
        // rather than command argv.
        if let Some(cwd) = opts.cwd {
            args.push("--cwd".to_owned());
            args.push(cwd.to_owned());
        }
        if let Some(user) = opts.user {
            args.push("--run-as".to_owned());
            args.push(user.to_owned());
        }
        if let Some(timeout) = opts.timeout {
            // gosti's `--timeout <sec>` is whole seconds (0 ⇒ no deadline).
            // Round any sub-second remainder up so a small positive deadline is
            // never silently dropped to "no timeout".
            let mut secs = timeout.as_secs();
            if timeout.subsec_nanos() > 0 {
                secs = secs.saturating_add(1);
            }
            args.push("--timeout".to_owned());
            args.push(secs.to_string());
        }
        // Everything after `--` is the guest command argv.
        args.push("--".to_owned());
        for part in cmd {
            args.push((*part).to_owned());
        }
        let data = self.invoke("exec", Some(vm), &args, None)?;

        let exit_code = data.get("exit_code").and_then(Value::as_i64).ok_or_else(|| {
            VmError::Other("gosti crud 'exec' data is missing 'exit_code'".to_owned())
        })?;
        let exit_code = i32::try_from(exit_code).map_err(|_| {
            VmError::Other(format!("gosti exec exit_code {exit_code} is out of range"))
        })?;
        let stdout = data
            .get("stdout")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .as_bytes()
            .to_vec();
        let stderr = data
            .get("stderr")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .as_bytes()
            .to_vec();
        Ok(ExecResult {
            exit_code,
            stdout,
            stderr,
        })
    }

    fn copy_to_vm(&self, vm: &VmId, host_path: &Path, guest_path: &str) -> Result<(), VmError> {
        self.ensure_local_copy("copy_to_vm")?;
        let host = path_arg(host_path)?;
        self.invoke(
            "copy_to_vm",
            Some(vm),
            &[vm.clone(), host, guest_path.to_owned()],
            None,
        )?;
        Ok(())
    }

    fn copy_from_vm(&self, vm: &VmId, guest_path: &str, host_path: &Path) -> Result<(), VmError> {
        self.ensure_local_copy("copy_from_vm")?;
        let host = path_arg(host_path)?;
        self.invoke(
            "copy_from_vm",
            Some(vm),
            &[vm.clone(), guest_path.to_owned(), host],
            None,
        )?;
        Ok(())
    }

    fn ssh_endpoint(&self, vm: &VmId) -> Result<SshEndpoint, VmError> {
        let data = self.invoke("ssh_endpoint", Some(vm), std::slice::from_ref(vm), None)?;
        parse_ssh_endpoint(data_field(&data, "ssh", "ssh_endpoint")?)
    }

    fn snapshot(&self, vm: &VmId, name: &str) -> Result<String, VmError> {
        let data = self.invoke("snapshot", Some(vm), &[vm.clone(), name.to_owned()], None)?;
        let snapshot = data_field(&data, "snapshot", "snapshot")?;
        Ok(snapshot
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                VmError::Other("gosti crud 'snapshot' data is missing snapshot.id".to_owned())
            })?
            .to_owned())
    }

    fn restore_snapshot(&self, vm: &VmId, snapshot: &str) -> Result<(), VmError> {
        self.invoke(
            "restore_snapshot",
            Some(vm),
            &[vm.clone(), snapshot.to_owned()],
            None,
        )?;
        Ok(())
    }

    fn list_snapshots(&self, vm: &VmId) -> Result<Vec<String>, VmError> {
        let data = self.invoke("list_snapshots", Some(vm), std::slice::from_ref(vm), None)?;
        let snapshots = data_field(&data, "snapshots", "list_snapshots")?;
        let array = snapshots.as_array().ok_or_else(|| {
            VmError::Other("gosti crud 'list_snapshots' data.snapshots is not an array".to_owned())
        })?;
        array
            .iter()
            .map(|value| {
                value
                    .as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| VmError::Other("gosti snapshot name is not a string".to_owned()))
            })
            .collect()
    }
}

/// Render a host path as a UTF-8 argv token, erroring on non-UTF-8 paths (the
/// crud CLI takes string arguments).
fn path_arg(path: &Path) -> Result<String, VmError> {
    path.to_str().map(str::to_owned).ok_or_else(|| {
        VmError::Other(format!(
            "non-UTF-8 host path cannot be a crud argument: {}",
            path.display()
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn remote_endpoint_normalizes_and_derives_authority() {
        let bare = RemoteEndpoint::new("127.0.0.1:8873", Some("t".into()));
        assert_eq!(bare.base_url, "http://127.0.0.1:8873");
        assert_eq!(bare.authority().as_deref(), Some("127.0.0.1:8873"));

        let url = RemoteEndpoint::new(" https://gosti.example/ ", Some("t".into()));
        assert_eq!(url.base_url, "https://gosti.example");
        assert_eq!(url.authority().as_deref(), Some("gosti.example:443"));

        let v6 = RemoteEndpoint::new("[::1]:9000", Some("t".into()));
        assert_eq!(v6.authority().as_deref(), Some("[::1]:9000"));
        let v6_default = RemoteEndpoint::new("http://[::1]", Some("t".into()));
        assert_eq!(v6_default.authority().as_deref(), Some("[::1]:80"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn remote_endpoint_debug_redacts_token_and_empty_token_is_none() {
        let remote = RemoteEndpoint::new("h:1", Some("s3cr3t-token".into()));
        let debug = format!("{:?}", GostiOrchestrator::remote("h:1", "s3cr3t-token"));
        assert!(
            !debug.contains("s3cr3t-token"),
            "token leaked into Debug: {debug}"
        );
        assert!(format!("{remote:?}").contains("<redacted>"));
        assert!(RemoteEndpoint::new("h:1", Some(String::new())).token.is_none());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn global_flags_precede_exec_separator() {
        let orch = GostiOrchestrator::with_binary("vm-harness")
            .with_backend("mock")
            .with_state_dir("/tmp/store");
        let argv = orch
            .crud_argv("exec", &["vm1".into(), "--".into(), "echo".into()])
            .expect("argv");
        assert_eq!(
            argv,
            [
                "crud",
                "exec",
                "--backend",
                "mock",
                "--state-dir",
                "/tmp/store",
                "vm1",
                "--",
                "echo"
            ]
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn remote_without_token_fails_closed_and_is_unavailable() {
        let orch = GostiOrchestrator {
            transport: Transport::Remote(RemoteEndpoint::new("127.0.0.1:1", None)),
            backend: None,
            state_dir: None,
            vm_locks: Arc::default(),
        };
        assert!(!orch.is_available());
        match orch.list_vms() {
            Err(VmError::OperationFailed(message)) => assert!(message.contains("no bearer token")),
            other => panic!("expected OperationFailed, got {other:?}"),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn vm_lock_is_shared_across_clones_and_distinct_per_name() {
        let a = GostiOrchestrator::with_binary("vm-harness");
        let b = a.clone();
        assert!(Arc::ptr_eq(&a.vm_lock("vm1"), &b.vm_lock("vm1")));
        assert!(!Arc::ptr_eq(&a.vm_lock("vm1"), &a.vm_lock("vm2")));
        let unrelated = GostiOrchestrator::with_binary("vm-harness");
        assert!(!Arc::ptr_eq(&a.vm_lock("vm1"), &unrelated.vm_lock("vm1")));
    }
}
