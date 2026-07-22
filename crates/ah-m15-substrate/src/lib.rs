// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
// cspell:words initialised

//! M15 — Tart + Incus local substrate lane (macOS-runnable container harness).
//!
//! This crate is the reusable substrate the container-based rungs of
//! M11/M12/M14 need. It exposes ONE portable harness API —
//! [`IncusSubstrate`] — that drives Incus **OS containers** (LXC, no
//! nested-KVM) identically on two hosts:
//!
//! - **macOS / Apple Silicon** ([`TartIncusSubstrate`]): a single Linux
//!   guest is booted through Apple's `Virtualization.framework` via the
//!   [`tart`](https://github.com/cirruslabs/tart) CLI, reusing the
//!   battle-tested [`ah_vm::backends::tart::TartOrchestrator`] (pull /
//!   clone / run / `tart ip --wait` / SSH-ready / exec / delete). Incus
//!   is initialised *inside* that guest and every container op is an
//!   `incus …` command executed over the guest's SSH transport.
//! - **Linux CI** ([`LinuxIncusSubstrate`]): the same `incus …` commands
//!   run directly on the host — no Tart layer.
//!
//! A test written once against [`IncusSubstrate`] therefore runs on
//! macOS-via-Tart and on Linux unchanged. Where neither substrate is
//! present the harness reports [`SubstrateAbsent`] with a human-readable
//! reason so callers can **skip cleanly** rather than fail.
//!
//! # Boundary note (which gates run here vs. stay Linux-CI)
//!
//! This substrate hosts the **container-based** process-level gates:
//! server-replica / session / isolation cells that need a Linux kernel
//! and OS containers but NOT nested virtualisation. The **nested-VM boot**
//! gates (KubeVirt / OpenStack cloud-adapter contract, "boot an AMI")
//! require `/dev/kvm`, which Apple's hypervisor does not expose to a
//! guest, and therefore remain Linux-CI only. See
//! `tests/m15-tart-incus/README.md` for the full enumeration.
//!
//! # Resource safety
//!
//! Every guest and every container this harness creates is namespaced with
//! the [`TEST_PREFIX`] and reclaimed on teardown (success OR failure).
//! [`IncusSubstrate::leak_scan`] asserts none survive.

use std::collections::HashMap;
use std::io::Read;
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use ah_vm::backends::tart::TartOrchestrator;
use ah_vm::{ExecOptions, VmError, VmOrchestrator};
use wait_timeout::ChildExt;

/// Readiness probes must finish comfortably inside nextest's per-test budget.
const INCUS_PROBE_TIMEOUT: Duration = Duration::from_secs(5);
/// Opted-in live operations may pull images or create storage and need a much
/// larger budget, but still must never block the harness forever.
const INCUS_COMMAND_TIMEOUT: Duration = Duration::from_secs(600);
const PIPE_DRAIN_TIMEOUT: Duration = Duration::from_secs(1);

/// Name prefix for every VM/container the M15 harness owns. The leak scan
/// and teardown only ever touch names carrying this prefix, so a
/// concurrent unrelated `tart`/`incus` workload is never disturbed.
pub const TEST_PREFIX: &str = "ah-m15";

/// Fixed name of the Tart Linux guest that hosts Incus. Using a stable
/// name (rather than a random ephemeral) makes `up`/`down`/`status`
/// idempotent and greppable.
pub const GUEST_NAME: &str = "ah-m15-incus-host";

/// Default Incus base image alias used for harness containers. The
/// upstream `images:` remote ships a minimal Ubuntu that boots in a
/// couple of seconds inside the guest.
pub const DEFAULT_CONTAINER_IMAGE: &str = "images:ubuntu/24.04";

/// Which concrete substrate a [`detect`] call resolved to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubstrateKind {
    /// Incus driven directly on a Linux host (CI lane).
    LinuxNative,
    /// Incus driven inside a Tart Linux guest on macOS.
    MacosTart,
}

impl std::fmt::Display for SubstrateKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SubstrateKind::LinuxNative => write!(f, "linux-native-incus"),
            SubstrateKind::MacosTart => write!(f, "macos-tart-incus"),
        }
    }
}

/// Returned when no usable substrate is present on the current host. The
/// `reason` is meant to be logged verbatim so a skipped test explains
/// itself.
#[derive(Clone, Debug)]
pub struct SubstrateAbsent {
    /// Human-readable explanation of why no substrate is available.
    pub reason: String,
}

impl std::fmt::Display for SubstrateAbsent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "substrate absent: {}", self.reason)
    }
}

impl std::error::Error for SubstrateAbsent {}

/// Result of running one `incus` (or in-container) command.
#[derive(Clone, Debug)]
pub struct CliOutput {
    /// Process exit code (`0` == success).
    pub exit_code: i32,
    /// Captured standard output.
    pub stdout: String,
    /// Captured standard error.
    pub stderr: String,
}

impl CliOutput {
    /// True when the command exited `0`.
    pub fn ok(&self) -> bool {
        self.exit_code == 0
    }

    /// `stdout` with surrounding whitespace trimmed.
    pub fn stdout_trimmed(&self) -> &str {
        self.stdout.trim()
    }
}

/// Errors surfaced by the harness. Substrate-absence is intentionally NOT
/// an error here — callers get that via [`detect`] returning
/// [`SubstrateAbsent`] so they can distinguish "cannot run" (skip) from
/// "ran and failed" (fail).
#[derive(Debug, thiserror::Error)]
pub enum HarnessError {
    /// A `tart`/VM operation failed.
    #[error("vm backend: {0}")]
    Vm(#[from] VmError),
    /// A local `incus` invocation could not be spawned.
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    /// An external command exceeded its explicit wall-clock budget and was
    /// terminated together with any descendants it spawned.
    #[error("command {command} timed out after {timeout:?}; stdout: {stdout}; stderr: {stderr}")]
    CommandTimeout {
        /// Sanitized command description.
        command: String,
        /// Applied wall-clock timeout.
        timeout: Duration,
        /// Partial standard output captured before termination.
        stdout: String,
        /// Partial standard error captured before termination.
        stderr: String,
    },
    /// A harness step failed with a descriptive message.
    #[error("{0}")]
    Failed(String),
}

/// Convenience result alias.
pub type Result<T> = std::result::Result<T, HarnessError>;

#[cfg(unix)]
const SIGKILL: i32 = 9;

#[cfg(unix)]
unsafe extern "C" {
    fn kill(pid: i32, signal: i32) -> i32;
}

#[cfg(unix)]
fn configure_child_process_group(command: &mut Command) {
    use std::os::unix::process::CommandExt;

    command.process_group(0);
}

#[cfg(not(unix))]
fn configure_child_process_group(_command: &mut Command) {}

#[cfg(unix)]
fn kill_child_process_group(child: &mut Child) {
    // `process_group(0)` makes the child's PID its process-group ID. Signalling
    // the negative ID terminates descendants too, so none can retain our output
    // pipe handles and keep the test process alive after the direct child exits.
    let process_group_id = -(child.id() as i32);
    // SAFETY: `process_group_id` identifies the group created immediately
    // before spawning this child; SIGKILL has no user-controlled value.
    unsafe {
        let _ = kill(process_group_id, SIGKILL);
    }
    let _ = child.kill();
}

#[cfg(not(unix))]
fn kill_child_process_group(child: &mut Child) {
    let _ = child.kill();
}

fn read_pipe(pipe: impl Read + Send + 'static) -> Receiver<std::io::Result<Vec<u8>>> {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut pipe = pipe;
        let mut bytes = Vec::new();
        let result = pipe.read_to_end(&mut bytes).map(|_| bytes);
        let _ = sender.send(result);
    });
    receiver
}

fn receive_pipe(
    receiver: &Receiver<std::io::Result<Vec<u8>>>,
    stream_name: &str,
    timeout: Duration,
) -> std::io::Result<Vec<u8>> {
    receiver.recv_timeout(timeout).map_err(|error| {
        let detail = match error {
            RecvTimeoutError::Timeout => "reader did not finish before the drain timeout",
            RecvTimeoutError::Disconnected => "reader disconnected before returning output",
        };
        std::io::Error::other(format!("{stream_name} {detail}"))
    })?
}

/// Execute an external harness command with bounded waiting and output drain.
///
/// The process-group boundary matters for CLIs which launch a helper and then
/// exit or wedge: killing only the direct child can leave a descendant holding
/// stdout/stderr open, which makes a test that has already returned appear to
/// hang forever to nextest.
fn command_output_with_timeout(mut command: Command, timeout: Duration) -> Result<Output> {
    let command_display = format!("{:?} {:?}", command.get_program(), command.get_args());
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    configure_child_process_group(&mut command);

    let mut child = command.spawn()?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| std::io::Error::other("child stdout was not piped"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| std::io::Error::other("child stderr was not piped"))?;
    let stdout_reader = read_pipe(stdout);
    let stderr_reader = read_pipe(stderr);

    let wait_result = match child.wait_timeout(timeout) {
        Ok(result) => result,
        Err(error) => {
            kill_child_process_group(&mut child);
            let _ = child.wait();
            return Err(error.into());
        }
    };
    let timed_out = wait_result.is_none();
    let status = match wait_result {
        Some(status) => status,
        None => {
            kill_child_process_group(&mut child);
            child.wait()?
        }
    };

    let stdout = match receive_pipe(&stdout_reader, "stdout", PIPE_DRAIN_TIMEOUT) {
        Ok(bytes) => bytes,
        Err(error) => {
            kill_child_process_group(&mut child);
            let _ = receive_pipe(&stderr_reader, "stderr", PIPE_DRAIN_TIMEOUT);
            return Err(error.into());
        }
    };
    let stderr = match receive_pipe(&stderr_reader, "stderr", PIPE_DRAIN_TIMEOUT) {
        Ok(bytes) => bytes,
        Err(error) => {
            kill_child_process_group(&mut child);
            return Err(error.into());
        }
    };

    if timed_out {
        return Err(HarnessError::CommandTimeout {
            command: command_display,
            timeout,
            stdout: String::from_utf8_lossy(&stdout).into_owned(),
            stderr: String::from_utf8_lossy(&stderr).into_owned(),
        });
    }

    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

/// The portable substrate API. Concrete impls provide [`kind`], the
/// low-level [`incus_cli`] transport, [`ensure_ready`] and [`teardown`];
/// every container operation is a provided method layered on
/// `incus_cli`, so a test written against this trait behaves identically
/// on both substrates.
///
/// [`kind`]: IncusSubstrate::kind
/// [`incus_cli`]: IncusSubstrate::incus_cli
/// [`ensure_ready`]: IncusSubstrate::ensure_ready
/// [`teardown`]: IncusSubstrate::teardown
pub trait IncusSubstrate {
    /// Which substrate this is.
    fn kind(&self) -> SubstrateKind;

    /// Bring the substrate to the point where `incus` commands succeed:
    /// on Linux, verify the daemon is reachable; on macOS, boot the Tart
    /// guest and initialise Incus (storage pool + bridge) inside it. Must
    /// be idempotent.
    fn ensure_ready(&mut self) -> Result<()>;

    /// Run one `incus …` command against the substrate's daemon and
    /// capture its output. `args` are the tokens AFTER the `incus`
    /// program name (e.g. `["list", "--format", "csv"]`).
    fn incus_cli(&self, args: &[&str]) -> Result<CliOutput>;

    /// Reclaim the substrate: destroy every harness-owned container and,
    /// on macOS, the Tart guest. Best-effort and idempotent; safe to call
    /// on both success and failure paths.
    fn teardown(&mut self) -> Result<()>;

    // ---- provided (shared) container operations -------------------------

    /// Launch a container from `image` under `name`. `name` MUST start
    /// with [`TEST_PREFIX`] so teardown/leak-scan can find it.
    fn launch_container(&self, name: &str, image: &str) -> Result<()> {
        if !name.starts_with(TEST_PREFIX) {
            return Err(HarnessError::Failed(format!(
                "container name '{name}' must start with the '{TEST_PREFIX}' harness prefix"
            )));
        }
        let out = self.incus_cli(&["launch", image, name])?;
        if !out.ok() {
            return Err(HarnessError::Failed(format!(
                "incus launch {image} {name} failed (exit {}): {}",
                out.exit_code,
                out.stderr.trim()
            )));
        }
        Ok(())
    }

    /// Wait until `incus exec <name> -- true` succeeds (container
    /// userspace is up), polling once a second up to `timeout`.
    fn wait_container_ready(&self, name: &str, timeout: Duration) -> Result<()> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Ok(out) = self.exec_in_container(name, &["true"]) {
                if out.ok() {
                    return Ok(());
                }
            }
            if Instant::now() >= deadline {
                return Err(HarnessError::Failed(format!(
                    "container '{name}' did not become ready within {timeout:?}"
                )));
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }

    /// Run `argv` inside container `name` (`incus exec <name> -- argv…`).
    fn exec_in_container(&self, name: &str, argv: &[&str]) -> Result<CliOutput> {
        let mut args: Vec<&str> = vec!["exec", name, "--"];
        args.extend_from_slice(argv);
        self.incus_cli(&args)
    }

    /// Force-destroy container `name` (`incus delete --force`). Missing
    /// containers are not an error.
    fn destroy_container(&self, name: &str) -> Result<()> {
        let out = self.incus_cli(&["delete", "--force", name])?;
        if out.ok() {
            return Ok(());
        }
        // A not-found delete is fine (idempotent teardown).
        let combined = format!("{}{}", out.stdout, out.stderr).to_lowercase();
        if combined.contains("not found") || combined.contains("no such") {
            return Ok(());
        }
        Err(HarnessError::Failed(format!(
            "incus delete --force {name} failed (exit {}): {}",
            out.exit_code,
            out.stderr.trim()
        )))
    }

    /// List every container name currently registered with the daemon.
    fn list_containers(&self) -> Result<Vec<String>> {
        let out = self.incus_cli(&["list", "--format", "csv", "-c", "n"])?;
        if !out.ok() {
            return Err(HarnessError::Failed(format!(
                "incus list failed (exit {}): {}",
                out.exit_code,
                out.stderr.trim()
            )));
        }
        Ok(out
            .stdout
            .lines()
            .map(|l| l.trim())
            .filter(|l| !l.is_empty())
            .map(|l| l.to_string())
            .collect())
    }

    /// Return the harness-owned containers (those carrying [`TEST_PREFIX`])
    /// still alive — the post-run leak scan asserts this is empty.
    fn leak_scan(&self) -> Result<Vec<String>> {
        Ok(self
            .list_containers()?
            .into_iter()
            .filter(|n| n.starts_with(TEST_PREFIX))
            .collect())
    }
}

// ---------------------------------------------------------------------------
// Linux-native substrate
// ---------------------------------------------------------------------------

/// Drives `incus` directly on a Linux host (the CI lane — no Tart).
pub struct LinuxIncusSubstrate {
    incus_bin: String,
    probe_timeout: Duration,
    command_timeout: Duration,
}

impl LinuxIncusSubstrate {
    /// Construct a Linux-native substrate. Does not verify reachability;
    /// call [`IncusSubstrate::ensure_ready`] for that.
    pub fn new() -> Self {
        Self {
            incus_bin: "incus".to_string(),
            probe_timeout: INCUS_PROBE_TIMEOUT,
            command_timeout: INCUS_COMMAND_TIMEOUT,
        }
    }

    fn incus_cli_with_timeout(&self, args: &[&str], timeout: Duration) -> Result<CliOutput> {
        let output = command_output_with_timeout(
            {
                let mut command = Command::new(&self.incus_bin);
                command.args(args);
                command
            },
            timeout,
        )?;
        Ok(CliOutput {
            exit_code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }
}

impl Default for LinuxIncusSubstrate {
    fn default() -> Self {
        Self::new()
    }
}

impl IncusSubstrate for LinuxIncusSubstrate {
    fn kind(&self) -> SubstrateKind {
        SubstrateKind::LinuxNative
    }

    fn ensure_ready(&mut self) -> Result<()> {
        let out = self.incus_cli_with_timeout(&["info"], self.probe_timeout)?;
        if out.ok() {
            Ok(())
        } else {
            Err(HarnessError::Failed(format!(
                "incus daemon not reachable ('incus info' exit {}): {}. \
                 Try 'sudo incus admin init --minimal'.",
                out.exit_code,
                out.stderr.trim()
            )))
        }
    }

    fn incus_cli(&self, args: &[&str]) -> Result<CliOutput> {
        self.incus_cli_with_timeout(args, self.command_timeout)
    }

    fn teardown(&mut self) -> Result<()> {
        // Reclaim only harness-owned containers; leave the daemon intact.
        for name in self.leak_scan().unwrap_or_default() {
            let _ = self.destroy_container(&name);
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// macOS Tart substrate
// ---------------------------------------------------------------------------

/// The shell run inside the Tart guest to install and initialise Incus.
/// Idempotent: re-running it on an already-initialised guest is a no-op.
/// Ubuntu 24.04 ships Incus in `universe`; the container `images:` remote
/// is preconfigured by the package.
const GUEST_INCUS_SETUP: &str = r#"
set -eu
export DEBIAN_FRONTEND=noninteractive
if ! command -v incus >/dev/null 2>&1; then
  sudo apt-get update -qq
  sudo apt-get install -y -qq incus >/dev/null
fi
sudo usermod -aG incus-admin "$(id -un)" 2>/dev/null || true
# `incus admin init --minimal` creates the `default` dir storage pool +
# `incusbr0` managed bridge and wires the default profile (root disk +
# nic). A fresh install ALREADY has an (empty) `default` profile, so we
# must gate on the storage POOL — not the profile — or launches fail with
# "Storage pool not found". Idempotent: skip if the pool already exists.
if ! sudo incus storage show default >/dev/null 2>&1; then
  sudo incus admin init --minimal
fi
# Belt-and-suspenders: ensure the default profile can actually place a
# container (a pre-existing empty default profile from the package is not
# touched by --minimal in every Incus version).
sudo incus profile device add default root disk path=/ pool=default 2>/dev/null || true
sudo incus profile device add default eth0 nic network=incusbr0 name=eth0 2>/dev/null || true
sudo incus version
"#;

/// Drives Incus inside a Tart Linux guest on Apple Silicon macOS.
///
/// Reuses [`TartOrchestrator`] for the whole VM lifecycle; every
/// container operation is an `sudo incus …` command executed over the
/// guest's SSH transport.
pub struct TartIncusSubstrate {
    orch: TartOrchestrator,
    guest: String,
    golden: String,
    booted: bool,
}

impl TartIncusSubstrate {
    /// Construct the Tart substrate. Returns [`SubstrateAbsent`] if `tart`
    /// is not usable on this host (not Apple Silicon macOS, or the binary
    /// is missing).
    pub fn new() -> std::result::Result<Self, SubstrateAbsent> {
        let orch = TartOrchestrator::new_linux_arm().map_err(|e| SubstrateAbsent {
            reason: format!("tart Linux-ARM backend unavailable: {e}"),
        })?;
        if !orch.is_available() {
            return Err(SubstrateAbsent {
                reason: "tart reports not-available (needs Apple Silicon macOS + sshpass)".into(),
            });
        }
        let golden = orch.golden_image();
        Ok(Self {
            orch,
            guest: GUEST_NAME.to_string(),
            golden,
            booted: false,
        })
    }

    /// Override the golden image the guest is cloned from (defaults to the
    /// cirruslabs Ubuntu Linux-ARM golden).
    pub fn with_golden(mut self, image: &str) -> Self {
        self.golden = image.to_string();
        self
    }

    /// Whether [`IncusSubstrate::ensure_ready`] has booted the guest in
    /// this process.
    pub fn is_booted(&self) -> bool {
        self.booted
    }

    /// Guest IP once booted, if known.
    pub fn guest_ip(&self) -> Option<String> {
        self.orch.get_vm(&self.guest).ok().and_then(|i| i.ssh_endpoint.map(|e| e.host))
    }

    fn guest_running(&self) -> bool {
        self.orch
            .get_vm(&self.guest)
            .map(|i| matches!(i.state, ah_vm::VmState::Running))
            .unwrap_or(false)
    }

    /// Run a raw command line in the guest (NOT inside a container),
    /// returning its captured output.
    fn guest_exec(&self, argv: &[&str]) -> Result<CliOutput> {
        let opts = ExecOptions {
            cwd: None,
            env: HashMap::new(),
            user: None,
            timeout: Some(Duration::from_secs(600)),
        };
        let res = self.orch.exec(&self.guest, argv, &opts)?;
        Ok(CliOutput {
            exit_code: res.exit_code,
            stdout: String::from_utf8_lossy(&res.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&res.stderr).into_owned(),
        })
    }
}

impl IncusSubstrate for TartIncusSubstrate {
    fn kind(&self) -> SubstrateKind {
        SubstrateKind::MacosTart
    }

    fn ensure_ready(&mut self) -> Result<()> {
        // 1. Ensure the golden is present (idempotent OCI pull).
        self.orch.pull_tart_image(&self.golden)?;

        // 2. Clone + boot the guest under our fixed name if not running.
        let existing = self.orch.list_tart_vms();
        if !existing.iter().any(|v| v == &self.guest) {
            self.orch.clone_tart_vm(&self.golden, &self.guest)?;
        }
        if !self.guest_running() {
            // start_vm runs `tart run` + `tart ip --wait` + SSH-ready probe.
            self.orch.start_vm(&self.guest)?;
        }
        self.booted = true;

        // 3. Install + initialise Incus inside the guest (idempotent).
        let out = self.guest_exec(&["sudo", "sh", "-c", GUEST_INCUS_SETUP])?;
        if !out.ok() {
            return Err(HarnessError::Failed(format!(
                "in-guest Incus setup failed (exit {}): {} / {}",
                out.exit_code,
                out.stdout.trim(),
                out.stderr.trim()
            )));
        }
        Ok(())
    }

    fn incus_cli(&self, args: &[&str]) -> Result<CliOutput> {
        // Every container op runs as `sudo incus …` inside the guest.
        let mut argv: Vec<&str> = vec!["sudo", "incus"];
        argv.extend_from_slice(args);
        self.guest_exec(&argv)
    }

    fn teardown(&mut self) -> Result<()> {
        // Best-effort: destroy harness containers first (so the guest
        // stops cleanly), then delete the guest VM entirely.
        if self.guest_running() {
            for name in self.leak_scan().unwrap_or_default() {
                let _ = self.destroy_container(&name);
            }
        }
        // Force-delete the guest regardless of container state.
        let _ = self.orch.delete_vm(&self.guest, true);
        self.booted = false;
        Ok(())
    }
}

/// Detect the best available substrate for the current host.
///
/// - On Linux with a reachable `incus` daemon → [`LinuxIncusSubstrate`].
/// - On Apple Silicon macOS with a working `tart` → [`TartIncusSubstrate`].
/// - Otherwise → [`SubstrateAbsent`] with a logged reason so the caller
///   can skip cleanly.
///
/// Note: this only checks *availability*, not readiness. Call
/// [`IncusSubstrate::ensure_ready`] on the returned substrate to actually
/// boot/verify it (that is where the time-consuming work happens).
pub fn detect() -> std::result::Result<Box<dyn IncusSubstrate>, SubstrateAbsent> {
    if cfg!(target_os = "linux") {
        if which::which("incus").is_err() {
            return Err(SubstrateAbsent {
                reason: "Linux host but 'incus' is not on PATH".into(),
            });
        }
        let mut s = LinuxIncusSubstrate::new();
        match s.ensure_ready() {
            Ok(()) => Ok(Box::new(s)),
            Err(e) => Err(SubstrateAbsent {
                reason: format!("Linux 'incus' present but not ready: {e}"),
            }),
        }
    } else if cfg!(target_os = "macos") {
        let s = TartIncusSubstrate::new()?;
        Ok(Box::new(s))
    } else {
        Err(SubstrateAbsent {
            reason: format!(
                "no M15 substrate on this OS ({}); needs Linux+Incus or macOS+Tart",
                std::env::consts::OS
            ),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    fn process_is_running(pid: u32) -> bool {
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            return false;
        };
        let Some((_, fields)) = stat.rsplit_once(") ") else {
            return false;
        };
        !matches!(fields.chars().next(), Some('Z' | 'X'))
    }

    #[cfg(target_os = "linux")]
    fn unique_test_path(kind: &str, test_name: &str) -> std::path::PathBuf {
        use std::time::{SystemTime, UNIX_EPOCH};

        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock before UNIX_EPOCH")
            .as_nanos();
        let base = if kind == "log" {
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/test-logs/ah-m15-substrate")
        } else {
            std::env::temp_dir().join("ah-m15-substrate-tests")
        };
        std::fs::create_dir_all(&base).expect("create M15 test output directory");
        base.join(format!(
            "{test_name}-{}-{timestamp}.{kind}",
            std::process::id()
        ))
    }

    #[test]
    fn kind_display_is_stable() {
        assert_eq!(SubstrateKind::LinuxNative.to_string(), "linux-native-incus");
        assert_eq!(SubstrateKind::MacosTart.to_string(), "macos-tart-incus");
    }

    #[test]
    fn cli_output_helpers() {
        let o = CliOutput {
            exit_code: 0,
            stdout: "  hi \n".into(),
            stderr: String::new(),
        };
        assert!(o.ok());
        assert_eq!(o.stdout_trimmed(), "hi");
        let bad = CliOutput {
            exit_code: 1,
            stdout: String::new(),
            stderr: "boom".into(),
        };
        assert!(!bad.ok());
    }

    #[test]
    fn launch_rejects_unprefixed_names() {
        // A substrate whose incus_cli is never reached because the name
        // guard fires first.
        struct Never;
        impl IncusSubstrate for Never {
            fn kind(&self) -> SubstrateKind {
                SubstrateKind::LinuxNative
            }
            fn ensure_ready(&mut self) -> Result<()> {
                Ok(())
            }
            fn incus_cli(&self, _args: &[&str]) -> Result<CliOutput> {
                panic!("incus_cli must not be called for an invalid name");
            }
            fn teardown(&mut self) -> Result<()> {
                Ok(())
            }
        }
        let err = Never.launch_container("not-prefixed", DEFAULT_CONTAINER_IMAGE).unwrap_err();
        assert!(err.to_string().contains("harness prefix"));
    }

    #[test]
    fn leak_scan_filters_by_prefix() {
        struct Fake;
        impl IncusSubstrate for Fake {
            fn kind(&self) -> SubstrateKind {
                SubstrateKind::LinuxNative
            }
            fn ensure_ready(&mut self) -> Result<()> {
                Ok(())
            }
            fn incus_cli(&self, args: &[&str]) -> Result<CliOutput> {
                // Emulate `incus list --format csv -c n`.
                assert_eq!(args, &["list", "--format", "csv", "-c", "n"]);
                Ok(CliOutput {
                    exit_code: 0,
                    stdout: format!("{TEST_PREFIX}-c1\nother-vm\n{TEST_PREFIX}-c2\n"),
                    stderr: String::new(),
                })
            }
            fn teardown(&mut self) -> Result<()> {
                Ok(())
            }
        }
        let leaks = Fake.leak_scan().unwrap();
        assert_eq!(
            leaks,
            vec![format!("{TEST_PREFIX}-c1"), format!("{TEST_PREFIX}-c2")]
        );
    }

    /// Regression: an installed but unreachable Incus client must not wedge
    /// substrate detection or leave helper descendants retaining output pipes.
    #[cfg(target_os = "linux")]
    #[test]
    fn hung_incus_probe_times_out_and_reaps_process_group() {
        use std::os::unix::fs::PermissionsExt;

        let fixture_dir = unique_test_path(
            "fixture",
            "hung-incus-probe-times-out-and-reaps-process-group",
        );
        std::fs::create_dir_all(&fixture_dir).expect("create hung Incus fixture directory");
        let script_path = fixture_dir.join("incus");
        let shell_pid_path = fixture_dir.join("shell.pid");
        let child_pid_path = fixture_dir.join("child.pid");
        std::fs::write(
            &script_path,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$$\" > '{}'\nsleep 300 &\nprintf '%s\\n' \"$!\" > '{}'\nwait\n",
                shell_pid_path.display(),
                child_pid_path.display()
            ),
        )
        .expect("write hung Incus fixture");
        std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755))
            .expect("make hung Incus fixture executable");

        let mut substrate = LinuxIncusSubstrate {
            incus_bin: script_path.to_string_lossy().into_owned(),
            probe_timeout: Duration::from_millis(250),
            command_timeout: Duration::from_secs(1),
        };
        let started = Instant::now();
        let result = substrate.ensure_ready();
        let elapsed = started.elapsed();

        let read_pid = |path: &std::path::Path| {
            std::fs::read_to_string(path).unwrap_or_default().trim().parse::<u32>().ok()
        };
        let shell_pid = read_pid(&shell_pid_path);
        let child_pid = read_pid(&child_pid_path);
        let cleanup_deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < cleanup_deadline
            && shell_pid.into_iter().chain(child_pid).any(process_is_running)
        {
            std::thread::sleep(Duration::from_millis(20));
        }
        let shell_running = shell_pid.is_some_and(process_is_running);
        let child_running = child_pid.is_some_and(process_is_running);

        let log_path =
            unique_test_path("log", "hung-incus-probe-times-out-and-reaps-process-group");
        std::fs::write(
            &log_path,
            format!(
                "fixture={}\nresult={result:#?}\nelapsed={elapsed:?}\nshell_pid={shell_pid:?}\nchild_pid={child_pid:?}\nshell_running={shell_running}\nchild_running={child_running}\n",
                fixture_dir.display()
            ),
        )
        .expect("write hung Incus regression log");
        let failure_hint = format!("full log: {}", log_path.display());

        assert!(
            matches!(result, Err(HarnessError::CommandTimeout { .. })),
            "hung readiness probe must return a typed timeout; {failure_hint}"
        );
        assert!(
            elapsed < Duration::from_secs(3),
            "hung readiness probe exceeded its bounded cleanup budget; {failure_hint}"
        );
        assert!(
            shell_pid.is_some(),
            "fixture shell did not start; {failure_hint}"
        );
        assert!(
            child_pid.is_some(),
            "fixture descendant did not start; {failure_hint}"
        );
        assert!(
            !shell_running,
            "fixture shell survived timeout; {failure_hint}"
        );
        assert!(
            !child_running,
            "fixture descendant survived timeout; {failure_hint}"
        );

        std::fs::remove_dir_all(&fixture_dir).expect("remove hung Incus fixture directory");
    }

    #[test]
    fn detect_reports_absence_reason_off_substrate() {
        // On this developer host `detect()` may succeed (macOS+Tart) or
        // return an absence reason. Either way the reason string, when
        // present, must be non-empty so a skip logs something useful.
        if let Err(absent) = detect() {
            assert!(!absent.reason.is_empty());
        }
    }
}
