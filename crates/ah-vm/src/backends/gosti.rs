// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! [`GostiOrchestrator`]: a thin subprocess binding to **gosti** (the Nim
//! `vm-harness` VM backend library).
//!
//! # What this is (and is not)
//!
//! This is the Rust side of the campaign decision recorded in
//! `reprobuild-specs/Sovereign-CI-Fleet-And-GOSTI-Substrate.milestones.org`
//! (milestone **GOSTI2**): there is exactly **one** implementation of the VM
//! backends — the Nim `gosti` library — and **no** parallel Rust backend code.
//! `GostiOrchestrator` implements the crate's existing
//! [`VmOrchestrator`](crate::VmOrchestrator) trait by driving the `vm-harness`
//! CLI's generic-CRUD façade as a subprocess and parsing its stable JSON
//! envelope. It carries **no** backend logic, no guest scripts, and no
//! output-envelope writer of its own: it marshals trait calls into `argv` and
//! unmarshals the JSON reply.
//!
//! # The wire contract (gosti PR-1, `src/vm_harness/crud.nim`)
//!
//! Every invocation is `vm-harness crud <verb> [<name>] [positionals…]
//! [--flags…]` and prints exactly one JSON object on stdout:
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
//! ## Exit-code → [`VmError`] mapping
//!
//! | exit | kind | [`VmError`] |
//! |---|---|---|
//! | 2 | bad-args | [`VmError::OperationFailed`] |
//! | 3 | not-found | [`VmError::NotFound`] |
//! | 4 | backend-unavailable | [`VmError::NotAvailable`] |
//! | 5 | backend-error | [`VmError::OperationFailed`] |
//! | 1 | internal | [`VmError::Other`] |
//!
//! ## Identity model
//!
//! gosti's CRUD identity is the caller's **logical VM name**, not an opaque
//! provider handle. The binding therefore uses the VM name as the trait's
//! [`VmId`]. When [`VmCreateOptions::name`] is `None`, the binding generates a
//! unique name (gosti's `create_vm` requires one).
//!
//! ## Forwarded inputs (GOSTI2 crud surface-growth)
//!
//! The grown `crud` surface (`CrudParams` in `crud.nim` + the `cmdCrud` parser
//! in `cli.nim`) now expresses inputs the binding previously fail-closed on, so
//! the binding **forwards** them:
//!
//! - [`VmCreateOptions::cloud_init`] → `--user-data <path>` (gosti reads the
//!   file itself; the binding forwards the caller's path). gosti's
//!   **backend-aware** guard succeeds on a backend that builds a NoCloud seed
//!   (libvirt) and returns `backend-unavailable` (exit 4) on one that does not
//!   — that rejection propagates as [`VmError::NotAvailable`], never swallowed.
//! - [`VmCreateOptions::ssh_user`] → `--ssh-user <user>` (accept-advisory).
//! - [`ExecOptions::cwd`] / [`ExecOptions::user`] / [`ExecOptions::timeout`] →
//!   `--cwd <dir>` / `--run-as <user>` / `--timeout <sec>`; gosti realises them
//!   as a portable, backend-agnostic guest-side argv wrap.
//!
//! ## Contract gaps (tracked for a gosti crud follow-up)
//!
//! A few trait inputs still cannot be honored. Rather than forward them
//! silently, the binding **rejects (fails closed)** — a silent drop would let a
//! caller boot a VM / run a command that quietly ignored what it asked for:
//!
//! - [`VmCreateOptions::mounts`] — the `--mount host:guest` flag parses, but no
//!   gosti backend attaches shares yet (gosti's backend-aware guard would
//!   reject with exit 4). To surface a precise, detail-carrying error instead
//!   of a bare `NotAvailable`, the binding rejects early. Lift this to forward
//!   `--mount host:guest` once a backend gains mount support.
//! - [`VmOrchestrator::list_images`] — no `list_images` verb; returns
//!   [`VmError::NotAvailable`] rather than a false "no images" success.
//! - [`SshEndpoint::identity_file`] — the wire `SshEndpoint` carries only an
//!   `auth` **kind** (`none`/`password`/`keyfile`), never a key path or
//!   password, so this is always `None`.
//! - Distinct "already exists" — gosti returns bad-args (exit 2) for a
//!   duplicate `create_vm`, so it maps to [`VmError::OperationFailed`], not
//!   [`VmError::AlreadyExists`].

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::orchestrator::{
    ExecOptions, ExecResult, SshEndpoint, VmCreateOptions, VmError, VmId, VmInfo, VmOrchestrator,
    VmState,
};
use crate::path_lookup::locate_program;

/// Environment variable overriding the `vm-harness` binary path.
pub const GOSTI_BINARY_ENV: &str = "AH_VM_HARNESS_BIN";

/// Environment variable selecting the gosti backend id passed as `--backend`.
pub const GOSTI_BACKEND_ENV: &str = "AH_VM_HARNESS_BACKEND";

/// Default `vm-harness` binary name (resolved on `$PATH`).
pub const DEFAULT_GOSTI_BINARY: &str = "vm-harness";

/// A [`VmOrchestrator`] that drives the gosti `vm-harness` CLI as a subprocess.
///
/// See the [module docs](self) for the wire contract, the verb mapping, and
/// the currently-inexpressible inputs.
#[derive(Clone, Debug)]
pub struct GostiOrchestrator {
    /// Path to (or bare name of) the `vm-harness` binary.
    binary: PathBuf,

    /// Optional gosti backend id forwarded as `--backend <id>`. `None` lets
    /// gosti resolve its own default backend.
    backend: Option<String>,
}

impl Default for GostiOrchestrator {
    fn default() -> Self {
        Self::new()
    }
}

impl GostiOrchestrator {
    /// Construct a binding using the `AH_VM_HARNESS_BIN` / `AH_VM_HARNESS_BACKEND`
    /// environment overrides, falling back to the bare `vm-harness` name on
    /// `$PATH` and gosti's own default backend.
    pub fn new() -> Self {
        let binary = std::env::var_os(GOSTI_BINARY_ENV)
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(DEFAULT_GOSTI_BINARY));
        let backend = std::env::var(GOSTI_BACKEND_ENV).ok().filter(|s| !s.is_empty());
        Self { binary, backend }
    }

    /// Construct a binding that invokes an explicit `vm-harness` binary path.
    ///
    /// This is the hook the hermetic contract gate uses to point the binding
    /// at a canned stub. The gosti backend is left to its own default.
    pub fn with_binary(binary: impl Into<PathBuf>) -> Self {
        Self {
            binary: binary.into(),
            backend: None,
        }
    }

    /// Select the gosti backend id forwarded as `--backend <id>`.
    #[must_use]
    pub fn with_backend(mut self, backend: impl Into<String>) -> Self {
        self.backend = Some(backend.into());
        self
    }

    /// The `vm-harness` binary this binding drives.
    pub fn binary(&self) -> &Path {
        &self.binary
    }

    // -----------------------------------------------------------------------
    // Subprocess invocation + envelope parsing
    // -----------------------------------------------------------------------

    /// Run `vm-harness crud <verb> <args…>` and return the parsed `data`
    /// object on success, or the mapped [`VmError`] on any non-zero exit.
    fn invoke(&self, verb: &str, args: &[String]) -> Result<Value, VmError> {
        let mut command = Command::new(&self.binary);
        command.arg("crud").arg(verb);
        if let Some(backend) = &self.backend {
            command.arg("--backend").arg(backend);
        }
        command.args(args);

        let output = match command.output() {
            Ok(output) => output,
            // A missing binary is the orchestrator being unavailable, not an
            // I/O fault the caller should treat as a backend error.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(VmError::NotAvailable(self.id()));
            }
            Err(error) => return Err(VmError::Io(error)),
        };

        let stdout = String::from_utf8_lossy(&output.stdout);
        let envelope: Option<Value> = serde_json::from_str(stdout.trim()).ok();

        match output.status.code() {
            Some(0) => {
                let envelope = envelope.ok_or_else(|| {
                    VmError::Other(format!(
                        "gosti crud '{verb}' exited 0 with non-JSON output: {}",
                        stdout.trim()
                    ))
                })?;
                if envelope.get("ok").and_then(Value::as_bool) != Some(true) {
                    return Err(VmError::Other(format!(
                        "gosti crud '{verb}' exited 0 but envelope is not ok: {}",
                        stdout.trim()
                    )));
                }
                Ok(envelope.get("data").cloned().unwrap_or(Value::Null))
            }
            Some(code) => Err(self.map_error(verb, code, envelope.as_ref())),
            None => Err(VmError::Other(format!(
                "gosti crud '{verb}' terminated by signal (no exit code)"
            ))),
        }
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
            // text is dropped in favour of the orchestrator id.
            4 => VmError::NotAvailable(self.id()),
            // bad-args (2) and backend-error (5) both surface as a failed
            // operation; the envelope message carries the detail.
            2 | 5 => VmError::OperationFailed(message),
            // internal (1) or anything unforeseen.
            _ => VmError::Other(message),
        }
    }

    /// Generate a unique VM name when the caller did not provide one (gosti's
    /// `create_vm` requires a name).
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

impl GostiOrchestrator {
    /// Build the `create_vm` positional + flag argv from create options.
    ///
    /// Since the GOSTI2 crud surface grew (gosti dev), this **forwards** every
    /// create input gosti can now express:
    ///
    /// - `cloud_init` → `--user-data <path>`. gosti reads the file itself, so
    ///   the binding forwards the caller's path directly (no host-side copy).
    ///   gosti applies a **backend-aware** guard: a backend that builds a
    ///   NoCloud seed (libvirt) succeeds; one that does not returns
    ///   `backend-unavailable` (exit 4), which propagates as
    ///   [`VmError::NotAvailable`] — the loud failure is preserved, never
    ///   swallowed.
    /// - `ssh_user` → `--ssh-user <user>` (accept-advisory in gosti).
    ///
    /// It still **fails closed** on [`VmCreateOptions::mounts`]: the
    /// `--mount host:guest` flag parses, but no gosti backend honors it yet
    /// (gosti's backend-aware guard would reject it with exit 4). Rather than
    /// spawn a subprocess only to receive a detail-less `NotAvailable`, the
    /// binding rejects early with a precise message naming the dropped input.
    /// When a gosti backend gains mount support this guard should be lifted to
    /// forward `--mount host:guest` (mirroring the cloud-init forwarding).
    fn create_args(opts: &VmCreateOptions, name: &str) -> Result<Vec<String>, VmError> {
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
        // Cloud-init user-data: gosti reads the file at `--user-data <path>`
        // itself, so forward the caller's path directly. Non-UTF-8 paths cannot
        // be a crud argument (mapped to a clear error, not a panic).
        if let Some(cloud_init) = opts.cloud_init {
            args.push("--user-data".to_owned());
            args.push(path_arg(cloud_init)?);
        }
        // SSH user: accept-advisory in gosti (a backend may ignore it).
        if let Some(ssh_user) = opts.ssh_user {
            args.push("--ssh-user".to_owned());
            args.push(ssh_user.to_owned());
        }
        Ok(args)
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
        // An absolute/relative path is usable when it points at a file; a bare
        // name is usable when it resolves on `$PATH`.
        if self.binary.components().count() > 1 || self.binary.is_absolute() {
            self.binary.is_file()
        } else {
            self.binary.to_str().map(|name| locate_program(name).is_some()).unwrap_or(false)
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
        let args = Self::create_args(opts, &name)?;
        let data = self.invoke("create_vm", &args)?;
        let vm = data_field(&data, "vm", "create_vm")?;
        Ok(parse_vm_info(vm)?.id)
    }

    fn start_vm(&self, vm: &VmId) -> Result<(), VmError> {
        self.invoke("start_vm", std::slice::from_ref(vm))?;
        Ok(())
    }

    fn stop_vm(&self, vm: &VmId, force: bool) -> Result<(), VmError> {
        let mut args = vec![vm.clone()];
        if force {
            args.push("--force".to_owned());
        }
        self.invoke("stop_vm", &args)?;
        Ok(())
    }

    fn delete_vm(&self, vm: &VmId, force: bool) -> Result<(), VmError> {
        let mut args = vec![vm.clone()];
        if force {
            args.push("--force".to_owned());
        }
        self.invoke("delete_vm", &args)?;
        Ok(())
    }

    fn get_vm(&self, vm: &VmId) -> Result<VmInfo, VmError> {
        let data = self.invoke("get_vm", std::slice::from_ref(vm))?;
        parse_vm_info(data_field(&data, "vm", "get_vm")?)
    }

    fn list_vms(&self) -> Result<Vec<VmInfo>, VmError> {
        let data = self.invoke("list_vms", &[])?;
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
        // Exec options gosti now realises as a portable, backend-agnostic
        // guest-side argv wrap (`--cwd`/`--run-as`/`--timeout`): forward them.
        // These must precede the `--` so gosti parses them as crud flags rather
        // than command argv.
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
        let data = self.invoke("exec", &args)?;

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
        let host = path_arg(host_path)?;
        self.invoke("copy_to_vm", &[vm.clone(), host, guest_path.to_owned()])?;
        Ok(())
    }

    fn copy_from_vm(&self, vm: &VmId, guest_path: &str, host_path: &Path) -> Result<(), VmError> {
        let host = path_arg(host_path)?;
        self.invoke("copy_from_vm", &[vm.clone(), guest_path.to_owned(), host])?;
        Ok(())
    }

    fn ssh_endpoint(&self, vm: &VmId) -> Result<SshEndpoint, VmError> {
        let data = self.invoke("ssh_endpoint", std::slice::from_ref(vm))?;
        parse_ssh_endpoint(data_field(&data, "ssh", "ssh_endpoint")?)
    }

    fn snapshot(&self, vm: &VmId, name: &str) -> Result<String, VmError> {
        let data = self.invoke("snapshot", &[vm.clone(), name.to_owned()])?;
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
        self.invoke("restore_snapshot", &[vm.clone(), snapshot.to_owned()])?;
        Ok(())
    }

    fn list_snapshots(&self, vm: &VmId) -> Result<Vec<String>, VmError> {
        let data = self.invoke("list_snapshots", std::slice::from_ref(vm))?;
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
