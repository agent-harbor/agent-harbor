// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Lima VM orchestrator backend for macOS.
//!
//! [`LimaOrchestrator`] manages Linux virtual machines on macOS via the
//! `limactl` CLI tool. Lima uses QEMU or Apple's Virtualization framework to
//! run lightweight Linux VMs with automatic file sharing, port forwarding,
//! and containerd integration.
//!
//! # Prerequisites
//!
//! - macOS host (Lima is macOS-only)
//! - `limactl` installed and available in `$PATH`
//!   (typically via `brew install lima`)
//!
//! # Lima CLI reference
//!
//! This implementation wraps the following `limactl` subcommands:
//!
//! | Operation | Command |
//! |-----------|---------|
//! | List VMs | `limactl list --json` |
//! | Create VM | `limactl create --name=<name> [--cpus=N] [--memory=NMiB] [--disk=NGiB] <template>` |
//! | Start VM | `limactl start <name>` |
//! | Stop VM | `limactl stop [-f] <name>` |
//! | Delete VM | `limactl delete [-f] <name>` |
//! | Exec | `limactl shell <name> -- <cmd...>` |
//! | Copy to VM | `limactl copy <host-path> <name>:<guest-path>` |
//! | Copy from VM | `limactl copy <name>:<guest-path> <host-path>` |
//! | SSH info | `limactl show-ssh --format=config <name>` |
//!
//! # NDJSON output format
//!
//! `limactl list --json` outputs newline-delimited JSON (NDJSON), where each
//! line is a self-contained JSON object. This is **not** a JSON array.
//! Each line has the form:
//!
//! ```json
//! {"name":"default","status":"Running","dir":"/Users/.../.lima/default","arch":"aarch64","sshLocalPort":60022,...}
//! ```
//!
//! See <https://lima-vm.io/docs/> for full documentation.

use ah_process_output::ReliableOutput;
use std::fs::File;
#[cfg(test)]
use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use fs2::FileExt;
use serde::{Deserialize, Serialize};

use crate::orchestrator::{durable_rename, open_alias_lock_file, sync_staged_artifact};
use crate::{
    ExecOptions, ExecResult, SshEndpoint, VmCreateOptions, VmError, VmId, VmInfo, VmOrchestrator,
    VmState,
};

// ---------------------------------------------------------------------------
// Well-known Lima templates
// ---------------------------------------------------------------------------

/// Well-known Lima VM templates that can be used with `limactl create`.
///
/// Lima ships with a set of built-in templates for popular Linux distributions.
/// These are returned by [`LimaOrchestrator::list_images`] as a convenience.
/// Users can also specify custom YAML files or URLs.
///
/// See <https://lima-vm.io/docs/templates/>
const WELL_KNOWN_TEMPLATES: &[&str] = &[
    "default",
    "ubuntu",
    "alpine",
    "fedora",
    "debian",
    "archlinux",
];

/// SSH login user baked into the `ah-linux-nixos-base` NixOS guest.
///
/// The base image (`nix/ah-linux-nixos-base.nix`) provisions an interactive
/// `agent` account (UID 605, `/home/agent`, passwordless sudo) with
/// `services.openssh` enabled and password auth disabled. When we boot a stored
/// qcow2 disk via a synthesized Lima YAML, we tell Lima to log in as this user
/// rather than the default (host-username) account Lima assumes for its own
/// cloud-images.
const LINUX_GUEST_SSH_USER: &str = "agent";

// ---------------------------------------------------------------------------
// Tolerating other instances being created or deleted concurrently
// ---------------------------------------------------------------------------
//
// Up to and including Lima 2.1.x, several `limactl` commands inspect *every*
// instance directory under `$LIMA_HOME` and abort when any one of them has no
// readable `lima.yaml`:
//
// - `limactl list` loads each instance and fails with
//   `unable to load instance <other>: open .../<other>/lima.yaml: no such file
//   or directory` (cmd/limactl/list.go, `listAction`).
// - `limactl delete`, `limactl stop` and `limactl start` finish with (`start`:
//   begin with) a network reconcile, `reconcile.Reconcile`
//   (pkg/networks/reconcile/reconcile.go), which runs `store.Inspect` on every
//   instance and returns the first error, printed as
//   `level=fatal msg="open .../<other>/lima.yaml: no such file or directory"`.
//
// An instance directory exists without a `lima.yaml` whenever another
// `limactl` process is in the middle of deleting it (`instance.Delete` is an
// `os.RemoveAll` of the directory, pkg/instance/delete.go), creating it
// (`instance.Create` makes the directory before writing `lima.yaml`,
// pkg/instance/create.go) or cloning into it. So when two agent sessions -- or
// two tests -- create or delete their own, distinct VMs at the same moment,
// one of them sees its `limactl` command exit 1 although its own instance was
// handled correctly (for `delete` and `stop`), or before it did anything (for
// `start` and `list`). Sources, at the release Agent Harbor's dev shell pins:
// <https://github.com/lima-vm/lima/blob/v2.1.1/pkg/networks/reconcile/reconcile.go#L27-L40>,
// <https://github.com/lima-vm/lima/blob/v2.1.1/cmd/limactl/delete.go#L42-L63>,
// <https://github.com/lima-vm/lima/blob/v2.1.1/cmd/limactl/list.go#L214-L220>.
//
// Lima 2.2.0 fixed this upstream (issue
// <https://github.com/lima-vm/lima/issues/5236>, commit
// <https://github.com/lima-vm/lima/commit/ce8b680933613eac5b8162126895cd7c2c04b9ed>):
// the reconcile skips such instances and `list` reports them as `Broken`.
// `limactl` comes from the user's `$PATH`, so older releases stay in use and
// the orchestrator must not turn another session's VM churn into a failure of
// its own operation. The condition is transient by construction -- the other
// process finishes its create or delete -- so a bounded retry is the correct
// response. The retry is keyed on the exact fatal message above and nothing
// else: every other `limactl` failure is reported on the first attempt.

/// How long and how often to retry a `limactl` command that failed only
/// because another instance was being created or deleted concurrently.
#[derive(Debug, Clone, Copy)]
struct InstanceChurnRetry {
    /// Total time after which the last failure is reported. A delete removes
    /// its directory in milliseconds; the budget is generous so that a slow
    /// disk or a `limactl clone` copying a disk image still settles.
    budget: Duration,
    /// Delay before the first retry; doubled after each attempt.
    initial_delay: Duration,
    /// Upper bound on the delay between attempts.
    max_delay: Duration,
}

/// The retry policy every [`LimaOrchestrator`] operation uses.
const INSTANCE_CHURN_RETRY: InstanceChurnRetry = InstanceChurnRetry {
    budget: Duration::from_secs(30),
    initial_delay: Duration::from_millis(100),
    max_delay: Duration::from_secs(2),
};

/// Whether `limactl` stderr shows the failure described above: a fatal error
/// because the directory of an instance *other than* `own_instance` has no
/// `lima.yaml` (yet, or any more).
///
/// `limactl` logs the error that made it exit on a line tagged `level=fatal`
/// (<https://github.com/lima-vm/lima/blob/v2.1.1/cmd/limactl/main.go#L55>;
/// its logger's text format is <https://github.com/sirupsen/logrus#formatters>).
/// The instance the command itself targets is excluded: `limactl stop` or
/// `start` of an instance that does not exist fails with the very same
/// message naming that instance, and that is a real error, not churn.
fn is_concurrent_instance_churn(stderr: &str, own_instance: Option<&str>) -> bool {
    const MISSING_YAML: &str = "/lima.yaml: no such file or directory";
    stderr.lines().filter(|line| line.contains("level=fatal")).any(|line| {
        line.match_indices(MISSING_YAML).any(|(index, _)| {
            // `.../<LIMA_HOME>/<instance>/lima.yaml`: the path segment before
            // `lima.yaml` names the instance whose directory is incomplete.
            let instance = line[..index].rsplit('/').next().unwrap_or_default();
            !instance.is_empty() && Some(instance) != own_instance
        })
    })
}

/// Build the [`VmError`] for a `limactl` command that exited unsuccessfully.
fn limactl_failure(args: &[&str], output: &Output) -> VmError {
    let stderr = String::from_utf8_lossy(&output.stderr);
    VmError::OperationFailed(format!(
        "limactl {} exited with {}: {}",
        args.first().unwrap_or(&"<unknown>"),
        output.status,
        stderr.trim()
    ))
}

// ---------------------------------------------------------------------------
// Diagnosing a failed `limactl start`
// ---------------------------------------------------------------------------
//
// `limactl start` (Lima 2.1.1) waits for the host agent's "running" event for
// at most `--timeout`, 10 minutes by default
// (<https://github.com/lima-vm/lima/blob/v2.1.1/pkg/instance/start.go#L41>,
// `watchHostAgentEvents` at L304-L388). The host agent emits that event only
// after the guest's SSH port has opened and every boot requirement has been
// met or has failed: with the vz driver, `AdditionalSetupForSSH` blocks on
// the guest's port 22 for up to 600 s before the first requirement is even
// tried (pkg/driver/vz/vm_darwin.go L107-L149,
// pkg/networks/usernet/client.go L133-L154), and each requirement is retried
// for up to 200 x 3 s (pkg/hostagent/requirements.go L20-L48). A guest that
// stalls anywhere in its boot therefore surfaces as
// `did not receive an event with the "running" status`, and `limactl` prints
// only the host agent's info-level lines, which say nothing about the guest.
// What the guest was doing is in the instance directory: the host agent's own
// log (`ha.stderr.log`) and the guest console (`serial*.log`; vz writes
// `serialv.log`, QEMU `serial.log`, `serialp.log` and `serialv.log`, see
// pkg/limatype/filenames/filenames.go). Both are recreated by each start
// (pkg/instance/start.go L196-L207; vz opens its console log without append,
// pkg/driver/vz/vm_darwin.go L376-L378), so a file not modified since this
// start began is left over from an earlier boot and is not reported.

/// The instance-directory log files whose tails a start failure reports, in
/// report order. `serial*.log` files are appended after these, sorted.
const START_FAILURE_LOGS: &[&str] = &["ha.stderr.log"];

/// At most this many trailing lines of each log are reported.
const START_FAILURE_LOG_TAIL_LINES: usize = 40;

/// At most this many trailing bytes of each log are read: the guest console
/// can be megabytes long, and only its end shows where the boot stopped.
const START_FAILURE_LOG_TAIL_BYTES: u64 = 16 * 1024;

/// Allowance for the file system's modification-time granularity when
/// deciding whether a log was written by the start that failed.
const START_FAILURE_LOG_MTIME_SLACK: Duration = Duration::from_secs(2);

/// The last `max_lines` lines of the final `max_bytes` bytes of `path`, with
/// terminal control sequences removed, or `None` when it cannot be read.
fn log_tail(path: &Path, max_bytes: u64, max_lines: usize) -> Option<String> {
    use std::io::{Read as _, Seek as _, SeekFrom};

    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let start = len.saturating_sub(max_bytes);
    file.seek(SeekFrom::Start(start)).ok()?;
    // `take`: a console that is still being written must not extend the read.
    let mut bytes = Vec::new();
    file.take(max_bytes).read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    let mut lines: Vec<&str> = text.lines().collect();
    // A read that began mid-file starts with a partial line.
    if start > 0 && !lines.is_empty() {
        lines.remove(0);
    }
    let skip = lines.len().saturating_sub(max_lines);
    let tail: Vec<String> =
        lines[skip..].iter().map(|line| strip_terminal_controls(line)).collect();
    Some(tail.join("\n"))
}

/// Remove ANSI escape sequences (`ESC [ ... final-byte` and other `ESC x`
/// pairs) and other control characters except tab from a guest console line,
/// which a boot log is full of (<https://ecma-international.org/publications-and-standards/standards/ecma-48/>,
/// §5.4 for the control-sequence syntax).
fn strip_terminal_controls(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.peek() == Some(&'[') {
                chars.next();
                // Parameter and intermediate bytes, then one final byte in
                // 0x40..=0x7e.
                for next in chars.by_ref() {
                    if ('\u{40}'..='\u{7e}').contains(&next) {
                        break;
                    }
                }
            } else {
                chars.next();
            }
        } else if c == '\t' || !c.is_control() {
            out.push(c);
        }
    }
    out
}

/// The tails of the host agent log and guest console logs in `instance_dir`
/// that were written at or after `since`, formatted for an error message;
/// empty when there are none.
fn start_failure_diagnostics(instance_dir: &Path, since: std::time::SystemTime) -> String {
    let mut logs: Vec<PathBuf> =
        START_FAILURE_LOGS.iter().map(|name| instance_dir.join(name)).collect();
    let mut serial: Vec<PathBuf> = std::fs::read_dir(instance_dir)
        .map(|entries| {
            entries
                .filter_map(|entry| entry.ok().map(|entry| entry.path()))
                .filter(|path| {
                    path.file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.starts_with("serial") && name.ends_with(".log"))
                })
                .collect()
        })
        .unwrap_or_default();
    serial.sort();
    logs.extend(serial);

    let threshold = since.checked_sub(START_FAILURE_LOG_MTIME_SLACK).unwrap_or(since);
    let mut report = String::new();
    for path in logs {
        let fresh = std::fs::metadata(&path)
            .and_then(|meta| meta.modified())
            .is_ok_and(|modified| modified >= threshold);
        if !fresh {
            continue;
        }
        let Some(tail) = log_tail(
            &path,
            START_FAILURE_LOG_TAIL_BYTES,
            START_FAILURE_LOG_TAIL_LINES,
        ) else {
            continue;
        };
        // An empty guest console is itself a finding: a guest that never
        // wrote to it did not get as far as starting a getty on it.
        let tail = if tail.trim().is_empty() {
            "(empty)".to_string()
        } else {
            tail
        };
        report.push_str(&format!(
            "\n--- last {START_FAILURE_LOG_TAIL_LINES} lines of {} ---\n{}",
            path.display(),
            tail
        ));
    }
    report
}

/// A failed `limactl start`, classified.
#[derive(Debug)]
struct StartFailure {
    /// The error, with the start's log tails appended.
    error: VmError,
    /// Whether the failure is the vz firmware stall (see
    /// [`is_vz_firmware_stall`]), which a fresh boot recovers from.
    firmware_stall: bool,
}

/// Whether a failed `limactl start` is the vz boot stall in which the guest
/// never left its firmware.
///
/// Observed with Lima 2.1.1's vz driver on macOS 26 (Apple silicon) in a few
/// percent of the boots of `tests/lima_integration.rs`, which boots three
/// VMs at once (the cause inside Virtualization.framework or the guest
/// firmware is unknown): the VM reaches
/// `VirtualMachineStateRunning`, after which its first vCPU executes guest
/// code at 100% CPU while the second is never brought up, the VM touches
/// about 150 MB of its memory (a booted guest: about 2 GB), never writes to
/// its disk (the disk's modification time stays at its creation) and never
/// writes to its console (`serialv.log`, where a booted Ubuntu prints its
/// login prompt within seconds). The host agent meanwhile waits for the
/// guest's SSH port (`AdditionalSetupForSSH`, up to 600 s) -- the DHCP lease
/// it resolves first is the one Lima pre-assigns, not one the guest took
/// (pkg/driver/vz/vm_darwin.go L200-L202 at v2.1.1) -- so `limactl start`
/// times out after 10 minutes having printed no boot requirement at all.
///
/// The signature is therefore, all of: `limactl` timed out waiting for the
/// "running" event; the vz VM had started; the host agent never got as far
/// as its first boot requirement; and the guest console this start created
/// is still empty. A guest that boots but fails later (cloud-init, mounts,
/// SSH) prints the requirements or writes its console, and is not matched.
/// Because the stalled guest wrote nothing to its disk, force-stopping it
/// and booting it again is safe.
fn is_vz_firmware_stall(
    limactl_error: &str,
    instance_dir: &Path,
    since: std::time::SystemTime,
) -> bool {
    const TIMED_OUT: &str = r#"did not receive an event with the \"running\" status"#;
    const VZ_STARTED: &str = "[VZ] - vm state change: running";
    const REACHED_REQUIREMENTS: &str = "Waiting for the essential requirement";
    if !limactl_error.contains(TIMED_OUT)
        || !limactl_error.contains(VZ_STARTED)
        || limactl_error.contains(REACHED_REQUIREMENTS)
    {
        return false;
    }
    let threshold = since.checked_sub(START_FAILURE_LOG_MTIME_SLACK).unwrap_or(since);
    std::fs::metadata(instance_dir.join("serialv.log")).is_ok_and(|console| {
        console.len() == 0 && console.modified().is_ok_and(|modified| modified >= threshold)
    })
}

/// Parse the NDJSON output of `limactl list --json`, one entry per line.
///
/// Empty lines are skipped; a line that is not a valid entry is an error.
fn parse_list_entries(output: &[u8]) -> Result<Vec<LimaListEntry>, VmError> {
    let text = String::from_utf8_lossy(output);
    let mut entries = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let entry: LimaListEntry = serde_json::from_str(trimmed).map_err(|e| {
            VmError::OperationFailed(format!(
                "failed to parse limactl JSON output: {e}: {trimmed}"
            ))
        })?;
        entries.push(entry);
    }
    Ok(entries)
}

/// Convert one `limactl list --json` entry into the backend-neutral [`VmInfo`].
fn vm_info_from_entry(entry: LimaListEntry) -> VmInfo {
    let state = parse_lima_status(&entry.status);

    // Build SSH endpoint only if the VM is running and has an SSH port.
    let ssh_endpoint = if state == VmState::Running {
        entry.ssh_local_port.map(|port| SshEndpoint {
            host: "127.0.0.1".to_string(),
            port,
            // Lima defaults to the current macOS username for SSH access.
            user: whoami_or_default(),
            identity_file: None,
        })
    } else {
        None
    };

    VmInfo {
        id: entry.name.clone(),
        name: entry.name,
        state,
        arch: entry.arch,
        // Lima runs Linux guests exclusively.
        os: Some("linux".to_string()),
        ssh_endpoint,
    }
}

// ---------------------------------------------------------------------------
// JSON deserialization types for limactl output
// ---------------------------------------------------------------------------

/// Represents a single VM entry from `limactl list --json` output.
///
/// Only the fields we need are included; unknown fields are silently ignored
/// via `#[serde(default)]` and `deny_unknown_fields` is not set.
///
/// The JSON format is NDJSON (one JSON object per line), documented at
/// <https://lima-vm.io/docs/>.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LimaListEntry {
    /// The instance name (e.g., "default").
    name: String,

    /// The lifecycle status string (e.g., "Running", "Stopped").
    status: String,

    /// CPU architecture of the guest (e.g., "x86_64", "aarch64").
    #[serde(default)]
    arch: Option<String>,

    /// The SSH local port forwarded to the guest's SSH server.
    #[serde(default)]
    ssh_local_port: Option<u16>,

    /// The directory on the host where Lima stores this instance's data.
    /// Recorded in Lima snapshot records (see `find_lima_dir`).
    #[serde(default)]
    dir: Option<String>,
}

/// Represents SSH connection details from `limactl show-ssh --format=config`.
///
/// We parse the SSH config format (key-value pairs) rather than JSON because
/// `limactl show-ssh` outputs OpenSSH config format by default.
#[derive(Debug, Default)]
struct LimaSshConfig {
    /// The hostname (typically "localhost" or "127.0.0.1").
    hostname: String,

    /// The port number.
    port: u16,

    /// The username.
    user: String,

    /// Path to the identity (private key) file.
    identity_file: Option<String>,
}

// ---------------------------------------------------------------------------
// LimaOrchestrator
// ---------------------------------------------------------------------------

/// Lima VM orchestrator for macOS.
///
/// Manages Linux VMs via the `limactl` CLI tool. Lima provides lightweight
/// Linux virtual machines on macOS using QEMU or Apple's Virtualization
/// framework (VZ).
///
/// # Construction
///
/// Use [`LimaOrchestrator::new`] to create an instance. The constructor
/// resolves the `limactl` binary path and verifies it is executable.
///
/// ```no_run
/// use ah_vm::backends::lima::LimaOrchestrator;
/// use ah_vm::VmOrchestrator;
///
/// let lima = LimaOrchestrator::new().expect("limactl not found");
/// assert_eq!(lima.id(), "lima");
/// ```
///
/// See <https://lima-vm.io/> for Lima documentation.
pub struct LimaOrchestrator {
    /// Absolute path to the `limactl` binary, resolved at construction time.
    limactl_path: String,
}

impl LimaOrchestrator {
    /// Create a new `LimaOrchestrator`.
    ///
    /// Searches for `limactl` in `$PATH` and verifies it can be executed.
    /// Returns [`VmError::NotAvailable`] if `limactl` is not found.
    ///
    /// # Errors
    ///
    /// - [`VmError::NotAvailable`] if `limactl` is not in `$PATH`.
    /// - [`VmError::Io`] if the PATH search fails due to an I/O error.
    pub fn new() -> Result<Self, VmError> {
        let path = resolve_limactl_path()?;
        Ok(Self { limactl_path: path })
    }

    /// Run a `limactl` command with the given arguments and capture output.
    ///
    /// Returns the raw [`std::process::Output`] on success, or a
    /// [`VmError::Io`] if the process could not be spawned.
    fn run_limactl(&self, args: &[&str]) -> Result<std::process::Output, VmError> {
        Command::new(&self.limactl_path)
            .args(args)
            .reliable_output()
            .map_err(VmError::Io)
    }

    /// Run a `limactl` command and return `Ok(())` if it exits with status 0.
    ///
    /// On non-zero exit, returns [`VmError::OperationFailed`] with the
    /// stderr output included in the error message.
    fn run_limactl_ok(&self, args: &[&str]) -> Result<(), VmError> {
        let output = self.run_limactl(args)?;
        if output.status.success() {
            Ok(())
        } else {
            Err(limactl_failure(args, &output))
        }
    }

    /// Run a `limactl` command, retrying while it fails only because another
    /// instance is being created or deleted concurrently (see
    /// [`is_concurrent_instance_churn`] and the section comment above it).
    ///
    /// - `own_instance` is the instance the command targets, if any; a missing
    ///   `lima.yaml` of that instance is not churn.
    /// - `on_success` turns the output of a successful run into the result.
    /// - `settled` is consulted after each such failure, before retrying. It
    ///   returns `Some(result)` when the operation's postcondition already
    ///   holds -- e.g. the instance a `delete` targeted is gone, because
    ///   `limactl` only failed in the reconcile that follows the deletion --
    ///   and `None` when the command must be run again.
    ///
    /// Any other failure, and a churn failure that outlasts `policy.budget`,
    /// is returned as [`VmError::OperationFailed`] carrying `limactl`'s stderr.
    fn retry_through_instance_churn<T>(
        &self,
        policy: InstanceChurnRetry,
        args: &[&str],
        own_instance: Option<&str>,
        on_success: impl Fn(Output) -> Result<T, VmError>,
        settled: impl Fn() -> Result<Option<T>, VmError>,
    ) -> Result<T, VmError> {
        let started = Instant::now();
        let mut delay = policy.initial_delay;
        loop {
            let output = self.run_limactl(args)?;
            if output.status.success() {
                return on_success(output);
            }
            let stderr = String::from_utf8_lossy(&output.stderr);
            if !is_concurrent_instance_churn(&stderr, own_instance) {
                return Err(limactl_failure(args, &output));
            }
            if let Some(result) = settled()? {
                tracing::debug!(
                    command = args.first().copied().unwrap_or_default(),
                    stderr = %stderr.trim(),
                    "limactl failed on another instance's concurrent create/delete after completing this operation"
                );
                return Ok(result);
            }
            if started.elapsed() + delay > policy.budget {
                return Err(limactl_failure(args, &output));
            }
            tracing::debug!(
                command = args.first().copied().unwrap_or_default(),
                retry_in_ms = delay.as_millis() as u64,
                stderr = %stderr.trim(),
                "limactl failed on another instance's concurrent create/delete; retrying"
            );
            std::thread::sleep(delay);
            delay = (delay * 2).min(policy.max_delay);
        }
    }

    /// Run `limactl delete` for `vm`, tolerating another instance's
    /// concurrent create/delete (see [`Self::retry_through_instance_churn`]).
    fn delete_instance(
        &self,
        vm: &VmId,
        force: bool,
        policy: InstanceChurnRetry,
    ) -> Result<(), VmError> {
        // Lima <= 2.1 reconciles networks after removing the instance, and
        // fails if another instance is being created or deleted at that
        // moment. The deletion this call asked for has happened by then, which
        // the instance's absence from `limactl list` confirms; if it is still
        // listed, the delete is run again.
        let args: &[&str] = if force {
            &["delete", "--force", vm]
        } else {
            &["delete", vm]
        };
        self.retry_through_instance_churn(
            policy,
            args,
            Some(vm),
            |_| Ok(()),
            || match self.get_vm(vm) {
                Err(VmError::NotFound(_)) => Ok(Some(())),
                Ok(_) => Ok(None),
                Err(error) => Err(error),
            },
        )
    }

    /// `settled` callback for [`Self::retry_through_instance_churn`]: the
    /// operation is complete when `vm` is listed in `state`.
    fn settled_in_state(&self, vm: &VmId, state: VmState) -> Result<Option<()>, VmError> {
        Ok((self.get_vm(vm)?.state == state).then_some(()))
    }

    /// Run `limactl list --json` and parse its output with `parse`.
    ///
    /// A failing `list` is an error, never an empty or partial inventory:
    /// callers treat absence from this list as [`VmError::NotFound`], so a
    /// swallowed failure would make an existing VM look deleted (and, e.g.,
    /// make a cleanup path skip deleting it). `list` changes nothing, so a
    /// churn failure is simply retried.
    fn list_instances<T>(&self, parse: impl Fn(&[u8]) -> Result<T, VmError>) -> Result<T, VmError> {
        self.retry_through_instance_churn(
            INSTANCE_CHURN_RETRY,
            &["list", "--json"],
            None,
            |output| parse(&output.stdout),
            || Ok(None),
        )
    }

    /// Parse NDJSON output from `limactl list --json` into [`VmInfo`] structs.
    ///
    /// Lima outputs one JSON object per line (NDJSON format), not a JSON array.
    /// Empty lines are skipped; a line that fails to parse is an error.
    fn parse_list_json(&self, output: &[u8]) -> Result<Vec<VmInfo>, VmError> {
        Ok(parse_list_entries(output)?.into_iter().map(vm_info_from_entry).collect())
    }

    /// Parse the SSH config output from `limactl show-ssh --format=config`.
    ///
    /// The output is in OpenSSH config format:
    /// ```text
    /// Host default
    ///   HostName 127.0.0.1
    ///   Port 60022
    ///   User johndoe
    ///   IdentityFile "/Users/johndoe/.lima/_config/user"
    ///   ...
    /// ```
    fn parse_ssh_config(output: &[u8]) -> LimaSshConfig {
        let text = String::from_utf8_lossy(output);
        let mut config = LimaSshConfig::default();

        for line in text.lines() {
            let trimmed = line.trim();
            // Split on first whitespace to get key and value.
            if let Some((key, value)) = trimmed.split_once(char::is_whitespace) {
                let value = value.trim();
                // SSH config keys are case-insensitive per the spec.
                match key.to_lowercase().as_str() {
                    "hostname" => config.hostname = value.to_string(),
                    "port" => {
                        if let Ok(port) = value.parse::<u16>() {
                            config.port = port;
                        }
                    }
                    "user" => config.user = value.to_string(),
                    "identityfile" => {
                        // The value may be quoted; strip surrounding quotes.
                        let unquoted = value.trim_matches('"');
                        config.identity_file = Some(unquoted.to_string());
                    }
                    _ => {
                        // Ignore other SSH config directives (StrictHostKeyChecking, etc.)
                    }
                }
            }
        }

        config
    }
}

// ---------------------------------------------------------------------------
// VmOrchestrator trait implementation
// ---------------------------------------------------------------------------

impl VmOrchestrator for LimaOrchestrator {
    fn id(&self) -> &'static str {
        "lima"
    }

    fn name(&self) -> &'static str {
        "Lima"
    }

    fn supported_platforms(&self) -> &'static [&'static str] {
        &["macos"]
    }

    fn is_available(&self) -> bool {
        // Verify that limactl can actually run by checking its version,
        // bounded: a `limactl` that never answers is not available.
        let mut probe = Command::new(&self.limactl_path);
        probe.arg("--version");
        super::tool_version_probe(probe).is_ok()
    }

    fn list_images(&self) -> Result<Vec<String>, VmError> {
        // Lima does not have a native "list images" command. We return the
        // well-known built-in templates plus every alias we have imported into
        // AH's Lima image store (`~/.ah/lima-images/<alias>.qcow2`). The latter
        // is what lets `ah browser run-script --os linux` detect whether the
        // `ah-linux-nixos-base` disk has already been materialized.
        let mut images: Vec<String> =
            WELL_KNOWN_TEMPLATES.iter().map(|s| (*s).to_string()).collect();
        let images_dir = lima_images_dir();
        let entries = match std::fs::read_dir(&images_dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(images),
            Err(error) => return Err(VmError::Io(error)),
        };
        for entry in entries {
            let entry = entry.map_err(VmError::Io)?;
            let path = entry.path();
            if entry.file_type().map_err(VmError::Io)?.is_file() && is_lima_disk_image(&path) {
                if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                    images.push(stem.to_string());
                }
            }
        }
        Ok(images)
    }

    fn import_image(&self, source: &Path, alias: &str) -> Result<String, VmError> {
        import_lima_image_atomically(source, alias, false)
    }

    fn import_image_replacing(&self, source: &Path, alias: &str) -> Result<String, VmError> {
        import_lima_image_atomically(source, alias, true)
    }

    fn create_vm(&self, opts: &VmCreateOptions) -> Result<VmId, VmError> {
        // Determine the VM name. If none is provided, let Lima auto-generate
        // one (but we prefer explicit names for traceability).
        let name = opts.name.unwrap_or("ah-vm").to_string();

        // Check if a VM with this name already exists.
        match self.get_vm(&name) {
            Ok(_) => return Err(VmError::AlreadyExists(name)),
            Err(VmError::NotFound(_)) => { /* good, no conflict */ }
            Err(e) => return Err(e),
        }

        // Build the limactl create command.
        // Usage: limactl create [--name=<name>] [--cpus=N] [--memory=NGiB]
        //        [--disk=NGiB] [--tty=false] <template-or-yaml>
        let name_flag = format!("--name={name}");
        let cpus_flag;
        let memory_flag;
        let disk_flag;

        let mut args: Vec<&str> = vec!["create", &name_flag];

        if let Some(cpus) = opts.cpus {
            cpus_flag = format!("--cpus={cpus}");
            args.push(&cpus_flag);
        }

        if let Some(memory_mb) = opts.memory_mb {
            // Lima's --memory flag expects a plain float in GiB (no suffix).
            let memory_gib = memory_mb as f64 / 1024.0;
            memory_flag = format!("--memory={memory_gib}");
            args.push(&memory_flag);
        }

        if let Some(disk_gb) = opts.disk_gb {
            // Lima's --disk flag expects a plain float in GiB (no suffix).
            disk_flag = format!("--disk={disk_gb}");
            args.push(&disk_flag);
        }

        // Disable interactive TTY prompts for automated use.
        args.push("--tty=false");

        // Resolve the positional image argument. Three cases, in priority order:
        //
        // 1. `opts.image` names (or is a path to) a stored qcow2 disk in AH's
        //    Lima image store — synthesize a Lima YAML that boots that disk and
        //    pass the YAML path. This is the `ah-linux-nixos-base` boot path.
        // 2. `opts.image` is a well-known Lima template name — pass it with the
        //    `template:` prefix so lima does not treat it as an instance name.
        // 3. Otherwise pass the raw string (custom YAML path or URL).
        //
        // `synth_yaml_path` (when present) is cleaned up after limactl consumes
        // it; limactl copies the YAML into `~/.lima/<name>/lima.yaml` at create
        // time, so the temp file is no longer needed afterwards.
        let positional_arg: String;
        let mut synth_yaml_path: Option<PathBuf> = None;
        if let Some(qcow2) = self.resolve_image_path(opts.image) {
            let arch = lima_host_arch();
            let ssh_user = opts.ssh_user.unwrap_or(LINUX_GUEST_SSH_USER);
            let yaml = lima_yaml_for_disk(&qcow2, arch, ssh_user);
            let path = lima_temp_yaml_path(&name);
            std::fs::write(&path, yaml).map_err(VmError::Io)?;
            positional_arg = path.to_string_lossy().into_owned();
            synth_yaml_path = Some(path);
        } else if WELL_KNOWN_TEMPLATES.contains(&opts.image) {
            positional_arg = format!("template:{}", opts.image);
        } else {
            positional_arg = opts.image.to_owned();
        }
        args.push(&positional_arg);

        let result = self.run_limactl_ok(&args);
        if let Some(path) = synth_yaml_path {
            let _ = std::fs::remove_file(path);
        }
        result?;

        Ok(name)
    }

    fn start_vm(&self, vm: &VmId) -> Result<(), VmError> {
        // Check if the VM exists first, to provide a better error message.
        let info = self.get_vm(vm)?;

        // Idempotent: if already running, return Ok.
        if info.state == VmState::Running {
            return Ok(());
        }

        // `limactl start` boots the VM and waits until SSH is available.
        // A guest that stalled in its firmware (see `is_vz_firmware_stall`)
        // never touched its disk, so it is force-stopped and booted once
        // more; any other failure, and a second stall, is reported.
        let first = match self.start_attempt(vm) {
            Ok(()) => return Ok(()),
            Err(StartFailure {
                error,
                firmware_stall: false,
            }) => return Err(error),
            Err(StartFailure {
                error,
                firmware_stall: true,
            }) => error,
        };
        tracing::warn!(
            vm = %vm,
            error = %first,
            "Lima VM stalled in its firmware before the guest started; force-stopping it and booting it once more"
        );
        self.stop_vm(vm, true).map_err(|stop_error| {
            VmError::OperationFailed(format!(
                "{first}\n--- force-stopping the stalled VM failed: {stop_error}"
            ))
        })?;
        self.start_attempt(vm).map_err(|StartFailure { error, .. }| match error {
            VmError::OperationFailed(second) => VmError::OperationFailed(format!(
                "{second}\n--- this was the second boot; the first matched the vz firmware-stall signature (empty guest console, SSH port never opened) and was force-stopped:\n{first}"
            )),
            other => other,
        })
    }

    fn stop_vm(&self, vm: &VmId, force: bool) -> Result<(), VmError> {
        // Verify the VM exists.
        let info = self.get_vm(vm)?;

        // Idempotent: if already stopped, return Ok.
        if info.state == VmState::Stopped {
            return Ok(());
        }

        // Lima <= 2.1 reconciles networks after the VM has stopped, and fails
        // if another instance is being created or deleted at that moment; the
        // VM is stopped by then. Re-running a graceful `limactl stop` on a
        // stopped VM is an error, so the VM's state decides first.
        let args: &[&str] = if force {
            &["stop", "--force", vm]
        } else {
            &["stop", vm]
        };
        self.retry_through_instance_churn(
            INSTANCE_CHURN_RETRY,
            args,
            Some(vm),
            |_| Ok(()),
            || self.settled_in_state(vm, VmState::Stopped),
        )
    }

    fn delete_vm(&self, vm: &VmId, force: bool) -> Result<(), VmError> {
        // Verify the VM exists.
        let info = self.get_vm(vm)?;

        // If not force and the VM is running, refuse to delete.
        if !force && info.state == VmState::Running {
            return Err(VmError::OperationFailed(format!(
                "cannot delete running VM '{vm}' without force=true; stop it first"
            )));
        }

        self.delete_instance(vm, force, INSTANCE_CHURN_RETRY)
    }

    fn get_vm(&self, vm: &VmId) -> Result<VmInfo, VmError> {
        // Use `limactl list --json` and filter by name, since Lima does not
        // have a dedicated "info" subcommand that outputs structured data.
        // Even if limactl exits with 0, stdout may be empty if no VMs exist.
        let vms = self.list_instances(|stdout| self.parse_list_json(stdout))?;

        vms.into_iter()
            .find(|v| v.id == *vm)
            .ok_or_else(|| VmError::NotFound(vm.clone()))
    }

    fn list_vms(&self) -> Result<Vec<VmInfo>, VmError> {
        self.list_instances(|stdout| self.parse_list_json(stdout))
    }

    fn exec(&self, vm: &VmId, cmd: &[&str], opts: &ExecOptions) -> Result<ExecResult, VmError> {
        // Verify the VM exists and is running.
        let info = self.get_vm(vm)?;
        if info.state != VmState::Running {
            return Err(VmError::OperationFailed(format!(
                "cannot exec on VM '{vm}': VM is not running (state: {})",
                info.state
            )));
        }

        // Build the limactl shell command.
        // Usage: limactl shell [--workdir=<dir>] <instance> [-- <cmd...>]
        //
        // All owned strings that args may borrow must be declared in the
        // same scope as `args` so they live long enough.
        let workdir_flag;
        let shell_cmd;
        let mut args: Vec<&str> = vec!["shell"];

        if let Some(cwd) = opts.cwd {
            workdir_flag = format!("--workdir={cwd}");
            args.push(&workdir_flag);
        }

        args.push(vm.as_str());
        args.push("--");

        // If environment variables or user are set, we need to wrap the command
        // in a shell invocation. Lima's `shell` command doesn't natively support
        // --user or --env flags, so we construct a shell snippet.
        if !opts.env.is_empty() || opts.user.is_some() {
            shell_cmd = build_shell_command(cmd, opts);
            args.push("sh");
            args.push("-c");
            args.push(&shell_cmd);
        } else {
            // No env vars or user override -- pass the command directly.
            args.extend(cmd.iter().copied());
        }

        let output = self.run_limactl(&args)?;

        Ok(ExecResult {
            exit_code: output.status.code().unwrap_or(-1),
            stdout: output.stdout,
            stderr: output.stderr,
        })
    }

    fn copy_to_vm(&self, vm: &VmId, host_path: &Path, guest_path: &str) -> Result<(), VmError> {
        // Verify the VM is running.
        let info = self.get_vm(vm)?;
        if info.state != VmState::Running {
            return Err(VmError::OperationFailed(format!(
                "cannot copy to VM '{vm}': VM is not running (state: {})",
                info.state
            )));
        }

        // limactl copy <host-path> <vm>:<guest-path>
        let dest = format!("{vm}:{guest_path}");
        let host_str = host_path.to_string_lossy();
        self.run_limactl_ok(&["copy", &host_str, &dest])
    }

    fn copy_from_vm(&self, vm: &VmId, guest_path: &str, host_path: &Path) -> Result<(), VmError> {
        // Verify the VM is running.
        let info = self.get_vm(vm)?;
        if info.state != VmState::Running {
            return Err(VmError::OperationFailed(format!(
                "cannot copy from VM '{vm}': VM is not running (state: {})",
                info.state
            )));
        }

        // limactl copy <vm>:<guest-path> <host-path>
        let src = format!("{vm}:{guest_path}");
        let host_str = host_path.to_string_lossy();
        self.run_limactl_ok(&["copy", &src, &host_str])
    }

    fn ssh_endpoint(&self, vm: &VmId) -> Result<SshEndpoint, VmError> {
        // Verify the VM exists and is running.
        let info = self.get_vm(vm)?;
        if info.state != VmState::Running {
            return Err(VmError::SshFailed(format!(
                "VM '{vm}' is not running (state: {}); SSH is not available",
                info.state
            )));
        }

        // Use `limactl show-ssh --format=config` to get connection details.
        // This provides the most complete SSH information including the
        // identity file path.
        let output = self.run_limactl(&["show-ssh", "--format=config", vm])?;

        if !output.status.success() {
            return Err(VmError::SshFailed(format!(
                "limactl show-ssh failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }

        let config = Self::parse_ssh_config(&output.stdout);

        if config.hostname.is_empty() || config.port == 0 {
            return Err(VmError::SshFailed(format!(
                "could not parse SSH config for VM '{vm}': \
                 hostname='{}', port={}",
                config.hostname, config.port
            )));
        }

        Ok(SshEndpoint {
            host: config.hostname,
            port: config.port,
            user: if config.user.is_empty() {
                whoami_or_default()
            } else {
                config.user
            },
            identity_file: config.identity_file.map(std::path::PathBuf::from),
        })
    }

    // -----------------------------------------------------------------------
    // M30: Snapshot/Restore parity
    //
    // Lima has no native snapshot/clone primitive. Per the M30 spec the
    // restore semantics on Lima are "stop + delete + create + start" from a
    // previously-recorded template. We capture this by writing a small JSON
    // file under `~/.cache/ah-vm/lima-snapshots/<vm>/<snap>.json` at
    // `snapshot` time that records the template/image to recreate from, plus
    // the resource shape (cpus/memory/disk). On `restore_snapshot` we read
    // that file and run the cycle.
    //
    // This is a cold "reset-to-template" rather than a true incremental
    // snapshot, but it matches the contract the M30 milestone documents and
    // gives every backend a uniform `snapshot create/restore` surface.
    // -----------------------------------------------------------------------

    fn snapshot(&self, vm: &VmId, name: &str) -> Result<String, VmError> {
        let _ = self.get_vm(vm)?;
        let snap_dir = lima_snapshot_dir(vm).map_err(VmError::Io)?;
        std::fs::create_dir_all(&snap_dir).map_err(VmError::Io)?;
        let snap_path = snap_dir.join(format!("{name}.json"));
        if snap_path.exists() {
            return Err(VmError::AlreadyExists(name.to_string()));
        }
        // Resolve the template/image used to create this VM by reading the
        // limactl config (best-effort). When the lima yaml is not available
        // we fall back to "default".
        let dir = self.find_lima_dir(vm).unwrap_or_default();
        let record = LimaSnapshotRecord {
            vm: vm.to_string(),
            name: name.to_string(),
            template: "default".to_string(),
            cpus: None,
            memory_mb: None,
            disk_gb: None,
            lima_dir: dir,
        };
        let json = serde_json::to_string_pretty(&record)
            .map_err(|e| VmError::OperationFailed(format!("serialize snapshot: {e}")))?;
        std::fs::write(&snap_path, json).map_err(VmError::Io)?;
        Ok(name.to_string())
    }

    fn restore_snapshot(&self, vm: &VmId, snapshot: &str) -> Result<(), VmError> {
        let snap_dir = lima_snapshot_dir(vm).map_err(VmError::Io)?;
        let snap_path = snap_dir.join(format!("{snapshot}.json"));
        if !snap_path.exists() {
            return Err(VmError::NotFound(format!(
                "snapshot '{snapshot}' not found for VM '{vm}'"
            )));
        }
        let raw = std::fs::read_to_string(&snap_path).map_err(VmError::Io)?;
        let record: LimaSnapshotRecord = serde_json::from_str(&raw)
            .map_err(|e| VmError::OperationFailed(format!("parse snapshot record: {e}")))?;
        // stop + delete + create + start.
        if let Ok(info) = self.get_vm(vm) {
            if info.state == VmState::Running {
                let _ = self.run_limactl_ok(&["stop", "--force", vm]);
            }
            let _ = self.run_limactl_ok(&["delete", "--force", vm]);
        }
        let create_opts = VmCreateOptions {
            name: Some(vm.as_str()),
            image: record.template.as_str(),
            cpus: record.cpus,
            memory_mb: record.memory_mb,
            disk_gb: record.disk_gb,
            mounts: Vec::new(),
            ssh_user: None,
            cloud_init: None,
        };
        self.create_vm(&create_opts)?;
        self.start_vm(vm)
    }

    fn list_snapshots(&self, vm: &VmId) -> Result<Vec<String>, VmError> {
        let snap_dir = lima_snapshot_dir(vm).map_err(VmError::Io)?;
        if !snap_dir.exists() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for entry in std::fs::read_dir(&snap_dir).map_err(VmError::Io)? {
            let entry = entry.map_err(VmError::Io)?;
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) == Some("json") {
                if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                    out.push(stem.to_string());
                }
            }
        }
        out.sort();
        Ok(out)
    }
}

impl LimaOrchestrator {
    /// Resolve a path-or-alias image reference to a stored qcow2 disk.
    ///
    /// Mirrors `QemuKvmOrchestrator::resolve_image_path`: a direct path to an
    /// existing disk image resolves to its canonical path; a bare alias resolves
    /// to `<images_dir>/<alias>.qcow2` (and a few sibling extensions). Returns
    /// `None` when nothing in AH's Lima image store matches, in which case
    /// `create_vm` falls back to the template / raw-string branches.
    fn resolve_image_path(&self, image: &str) -> Option<PathBuf> {
        let direct = Path::new(image);
        if direct.is_file() && is_lima_disk_image(direct) {
            return direct.canonicalize().ok();
        }

        // A path-like reference that is not an existing disk cannot be an alias.
        if image.contains(std::path::MAIN_SEPARATOR) {
            return None;
        }

        let images_dir = lima_images_dir();
        let candidates = [
            images_dir.join(image),
            images_dir.join(format!("{image}.qcow2")),
            images_dir.join(format!("{image}.qcow")),
            images_dir.join(format!("{image}.img")),
            images_dir.join(format!("{image}.raw")),
        ];
        for candidate in candidates {
            if candidate.is_file() && is_lima_disk_image(&candidate) {
                return candidate.canonicalize().ok();
            }
        }
        None
    }

    /// Run `limactl start` for `vm` once, retrying only through other
    /// instances' concurrent create/delete (Lima <= 2.1 runs its network
    /// reconcile *before* launching the VM, so such a failure left this VM
    /// untouched; `limactl start` of a running VM exits 0).
    fn start_attempt(&self, vm: &VmId) -> Result<(), StartFailure> {
        let began = std::time::SystemTime::now();
        self.retry_through_instance_churn(
            INSTANCE_CHURN_RETRY,
            &["start", "--tty=false", vm],
            Some(vm),
            |_| Ok(()),
            || self.settled_in_state(vm, VmState::Running),
        )
        .map_err(|error| self.start_failure(vm, began, error))
    }

    /// Classify a failed `limactl start` of `vm` that began at `began`, and
    /// append to its error the tails of the logs that start wrote in the
    /// instance directory (see [`start_failure_diagnostics`]): without them
    /// a guest that never came up is undiagnosable, because the instance is
    /// usually deleted by the caller's cleanup right after. Only
    /// [`VmError::OperationFailed`] (a `limactl` exit) is extended; the
    /// lookup is best-effort and never replaces the original error.
    fn start_failure(
        &self,
        vm: &str,
        began: std::time::SystemTime,
        error: VmError,
    ) -> StartFailure {
        let VmError::OperationFailed(message) = error else {
            return StartFailure {
                error,
                firmware_stall: false,
            };
        };
        let Some(dir) = self.find_lima_dir(vm).map(PathBuf::from) else {
            return StartFailure {
                error: VmError::OperationFailed(message),
                firmware_stall: false,
            };
        };
        StartFailure {
            firmware_stall: is_vz_firmware_stall(&message, &dir, began),
            error: VmError::OperationFailed(format!(
                "{message}{}",
                start_failure_diagnostics(&dir, began)
            )),
        }
    }

    /// Best-effort lookup of the per-instance lima dir on disk.
    fn find_lima_dir(&self, vm: &str) -> Option<String> {
        let entries = self.list_instances(parse_list_entries).ok()?;
        entries.into_iter().find(|entry| entry.name == vm).and_then(|entry| entry.dir)
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct LimaSnapshotRecord {
    vm: String,
    name: String,
    template: String,
    cpus: Option<u32>,
    memory_mb: Option<u32>,
    disk_gb: Option<u32>,
    lima_dir: String,
}

fn lima_snapshot_dir(vm: &str) -> std::io::Result<PathBuf> {
    let base =
        std::env::var("AH_VM_LIMA_SNAPSHOT_DIR")
            .ok()
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
                PathBuf::from(home).join(".cache").join("ah-vm").join("lima-snapshots")
            });
    Ok(base.join(vm))
}

// ---------------------------------------------------------------------------
// Lima image store (`ah-linux-nixos-base` boot path)
// ---------------------------------------------------------------------------

/// Directory under AH's control where imported Lima base-image qcow2 disks are
/// stored. Defaults to `~/.ah/lima-images`; overridable via `AH_LIMA_IMAGES_DIR`
/// for hermetic tests.
fn lima_images_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("AH_LIMA_IMAGES_DIR") {
        return PathBuf::from(dir);
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home).join(".ah").join("lima-images")
}

/// Whether `path` looks like a disk image we can boot / import.
fn is_lima_disk_image(path: &Path) -> bool {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    matches!(ext, "qcow2" | "qcow" | "img" | "raw")
}

/// Map a bare alias to the on-disk file name used in the Lima image store.
///
/// Rejects path separators and relative-directory syntax so an alias can never
/// escape the image store. Mirrors `qemu_kvm::image_alias_file_name`.
fn lima_image_alias_file_name(alias: &str) -> Result<String, VmError> {
    if alias.is_empty() || alias == "." || alias == ".." {
        return Err(VmError::OperationFailed(
            "Lima image alias must not be empty or relative-directory syntax".to_owned(),
        ));
    }
    if alias.contains('/') || alias.contains('\\') {
        return Err(VmError::OperationFailed(format!(
            "Lima image alias '{alias}' must not contain path separators"
        )));
    }
    if is_lima_disk_image(Path::new(alias)) {
        Ok(alias.to_owned())
    } else {
        Ok(format!("{alias}.qcow2"))
    }
}

/// Locked staging transaction for one Lima image alias. The fixed
/// `.importing` path is safe because every writer holds the alias lock; it also
/// lets a later import clean residue left by a terminated process.
struct LimaImageAliasUpdate {
    _lock: File,
    tmp: PathBuf,
    dest: PathBuf,
}

impl LimaImageAliasUpdate {
    fn acquire(dest: &Path) -> Result<Self, VmError> {
        let file_name = dest
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| VmError::OperationFailed("invalid Lima image alias path".to_owned()))?;
        let lock_path = dest.with_file_name(format!("{file_name}.lock"));
        let lock = open_alias_lock_file(&lock_path)?;
        lock.lock_exclusive().map_err(VmError::Io)?;

        let tmp = dest.with_file_name(format!("{file_name}.importing"));
        match std::fs::symlink_metadata(&tmp) {
            Ok(metadata) if metadata.file_type().is_file() || metadata.file_type().is_symlink() => {
                std::fs::remove_file(&tmp).map_err(VmError::Io)?;
            }
            Ok(_) => {
                return Err(VmError::OperationFailed(format!(
                    "Lima image staging path is not a file: {}",
                    tmp.display()
                )));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(VmError::Io(error)),
        }
        Ok(Self {
            _lock: lock,
            tmp,
            dest: dest.to_path_buf(),
        })
    }

    fn tmp_path(&self) -> &Path {
        &self.tmp
    }

    fn commit(self) -> Result<(), VmError> {
        durable_rename(&self.tmp, &self.dest)
    }
}

impl Drop for LimaImageAliasUpdate {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.tmp);
    }
}

fn import_lima_image_atomically(
    source: &Path,
    alias: &str,
    replace_existing: bool,
) -> Result<String, VmError> {
    let source_image = resolve_lima_import_source(source)?;
    let images_dir = lima_images_dir();
    std::fs::create_dir_all(&images_dir).map_err(VmError::Io)?;
    let dest = images_dir.join(lima_image_alias_file_name(alias)?);
    let update = LimaImageAliasUpdate::acquire(&dest)?;
    if !replace_existing && dest.exists() {
        return Err(VmError::AlreadyExists(alias.to_owned()));
    }

    match source_image.extension().and_then(|ext| ext.to_str()) {
        Some("qcow2" | "qcow") => {
            std::fs::copy(&source_image, update.tmp_path())
                .map(|_| ())
                .map_err(VmError::Io)?;
        }
        Some("raw" | "img") => {
            let output = Command::new("qemu-img")
                .args([
                    "convert",
                    "-O",
                    "qcow2",
                    &source_image.to_string_lossy(),
                    &update.tmp_path().to_string_lossy(),
                ])
                .reliable_output()
                .map_err(VmError::Io)?;
            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                return Err(VmError::OperationFailed(format!(
                    "qemu-img convert failed: {}",
                    stderr.trim()
                )));
            }
        }
        other => {
            return Err(VmError::OperationFailed(format!(
                "unsupported Lima image import format for {}: {:?}",
                source_image.display(),
                other
            )));
        }
    }

    sync_staged_artifact(update.tmp_path()).map_err(VmError::Io)?;
    update.commit()?;
    Ok(alias.to_owned())
}

/// Resolve an import source (a disk image file, or a directory containing one —
/// e.g. a `nix build` result dir) to the concrete disk image path.
/// Mirrors `qemu_kvm::resolve_import_source`.
fn resolve_lima_import_source(source: &Path) -> Result<PathBuf, VmError> {
    if source.is_file() {
        if is_lima_disk_image(source) {
            return Ok(source.to_path_buf());
        }
        return Err(VmError::OperationFailed(format!(
            "Lima image import source is not a supported disk image: {}",
            source.display()
        )));
    }

    if !source.is_dir() {
        return Err(VmError::NotFound(format!(
            "Lima image import source not found: {}",
            source.display()
        )));
    }

    let mut fallback = None;
    let entries = std::fs::read_dir(source).map_err(VmError::Io)?;
    for entry in entries {
        let path = entry.map_err(VmError::Io)?.path();
        if !path.is_file() || !is_lima_disk_image(&path) {
            continue;
        }
        match path.extension().and_then(|ext| ext.to_str()) {
            Some("qcow2" | "qcow") => return Ok(path),
            Some("raw" | "img") if fallback.is_none() => fallback = Some(path),
            _ => {}
        }
    }

    fallback.ok_or_else(|| {
        VmError::NotFound(format!(
            "no supported disk image found in import directory {}",
            source.display()
        ))
    })
}

/// Map the host CPU architecture to the string Lima expects in an `images:`
/// entry (`aarch64` / `x86_64`).
fn lima_host_arch() -> &'static str {
    match std::env::consts::ARCH {
        "aarch64" | "arm64" => "aarch64",
        "x86_64" | "amd64" => "x86_64",
        // Best-effort: pass through anything else and let Lima validate.
        other => other,
    }
}

/// Path for the temporary synthesized Lima YAML used when booting a stored
/// qcow2. Lives in the system temp dir; `create_vm` removes it after limactl
/// consumes it.
fn lima_temp_yaml_path(name: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!(
        "ah-lima-{name}-{}-{nanos}.yaml",
        std::process::id()
    ))
}

/// Synthesize a minimal Lima YAML that boots a stored qcow2 disk.
///
/// This is a **pure** function (no I/O) so it is unit-testable without
/// `limactl`. The output is a Lima instance config with:
///
/// - a single `images:` entry pointing `location` at the qcow2 with its `arch`;
/// - `ssh.loadDotSSHPubKeys: true` so the host's `~/.ssh/*.pub` keys are
///   injected into the guest at first boot;
/// - a `user.name` matching the guest's login account (the NixOS base image's
///   `agent` user);
/// - empty `mounts` (no writable host mounts are needed for M0).
///
/// # Lima `images:` schema
///
/// Lima's `images[]` entries take `location` (a local absolute path, `file://`,
/// or http(s) URL) and `arch`, with an **optional** `digest`. For a local file
/// `location`, Lima does not require a digest, so we omit it here to keep this
/// function pure. If a real-limactl check shows a digest is mandatory for local
/// files, add it in `create_vm` (where file I/O is already happening) rather
/// than in this pure helper.
fn lima_yaml_for_disk(qcow2: &Path, arch: &str, ssh_user: &str) -> String {
    #[derive(Serialize)]
    struct ImageEntry<'a> {
        location: String,
        arch: &'a str,
    }
    #[derive(Serialize)]
    struct SshBlock {
        #[serde(rename = "loadDotSSHPubKeys")]
        load_dot_ssh_pub_keys: bool,
    }
    #[derive(Serialize)]
    struct UserBlock<'a> {
        name: &'a str,
    }
    #[derive(Serialize)]
    struct DiskConfig<'a> {
        images: Vec<ImageEntry<'a>>,
        mounts: Vec<serde_yaml::Value>,
        ssh: SshBlock,
        user: UserBlock<'a>,
    }

    let config = DiskConfig {
        images: vec![ImageEntry {
            location: qcow2.to_string_lossy().into_owned(),
            arch,
        }],
        mounts: Vec::new(),
        ssh: SshBlock {
            load_dot_ssh_pub_keys: true,
        },
        user: UserBlock { name: ssh_user },
    };

    serde_yaml::to_string(&config).expect("serialize Lima disk config to YAML")
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Resolve the invocation name for the `limactl` binary.
///
/// Does **not** shell out to `which`/`where`, despite what this comment used to
/// claim. It probes `limactl --version` and lets the OS resolve the name from
/// `$PATH`, then returns the bare name so every later invocation resolves the
/// same way. That is deliberate — it costs one exec instead of two, needs no
/// external tool, and cannot go stale between the lookup and the call — but the
/// stale comment described a lookup that does not happen, which is exactly the
/// kind of claim a reader would build on.
///
/// # Errors
///
/// Returns [`VmError::NotAvailable`] if `limactl` cannot be executed from
/// `$PATH`, or if it runs but exits non-zero.
fn resolve_limactl_path() -> Result<String, VmError> {
    // Attempt to run `limactl --version` to both verify it exists and get
    // its path. We use the command name directly and let the OS resolve it
    // from $PATH, which is more portable than relying on `which`.
    let mut probe = Command::new("limactl");
    probe.arg("--version");
    let output = super::tool_version_probe(probe).map_err(|error| {
        if error.is_not_found() {
            VmError::NotAvailable("limactl not found in PATH")
        } else {
            VmError::NotAvailable("limactl --version did not answer")
        }
    })?;

    if output.status.success() {
        // limactl is available; return the command name (the OS will
        // resolve it from PATH each time we invoke it).
        Ok("limactl".to_string())
    } else {
        Err(VmError::NotAvailable(
            "limactl found but returned non-zero exit code",
        ))
    }
}

/// Map a Lima status string to the corresponding [`VmState`].
///
/// Lima uses the following status strings (case-sensitive):
/// - `"Running"` -- the VM is booted and SSH is available
/// - `"Stopped"` -- the VM exists but is not running
/// - `"Starting"` -- the VM is in the process of booting (rarely seen in list output)
/// - `"Broken"` -- the VM is in a broken state
///
/// Any unrecognized status is mapped to [`VmState::Error`] to surface
/// unexpected backend states.
fn parse_lima_status(status: &str) -> VmState {
    match status {
        "Running" => VmState::Running,
        "Stopped" => VmState::Stopped,
        // Lima may report this during long boot sequences.
        "Starting" => VmState::Starting,
        // Lima reports "Broken" when a VM's state files are corrupt or
        // when a previous start/stop operation failed partway through.
        "Broken" => VmState::Error,
        // Unknown statuses are treated as errors.
        _ => VmState::Error,
    }
}

/// Get the current username, falling back to `"lima"` if detection fails.
///
/// Lima configures SSH access using the macOS username by default.
fn whoami_or_default() -> String {
    std::env::var("USER")
        .or_else(|_| std::env::var("LOGNAME"))
        .unwrap_or_else(|_| "lima".to_string())
}

/// Escape a string for safe embedding in a shell command.
///
/// Wraps the value in single quotes and escapes embedded single quotes using
/// the standard `'\''` technique (end current quote, insert escaped quote,
/// restart quoting).
fn shell_escape(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

fn build_shell_command(cmd: &[&str], opts: &ExecOptions) -> String {
    let mut command = Vec::new();

    // If a user is specified, switch first, then pass env directly
    // to the target command. sudo's default env reset would otherwise
    // discard stage variables exported by the parent shell.
    if let Some(user) = opts.user {
        command.push("sudo".to_string());
        command.push("-u".to_string());
        command.push(shell_escape(user));
        command.push("--".to_string());
    }

    if !opts.env.is_empty() {
        command.push("env".to_string());
        for (key, value) in &opts.env {
            command.push(shell_escape(&format!("{key}={value}")));
        }
    }

    for part in cmd {
        command.push(shell_escape(part));
    }

    command.join(" ")
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

// Test code is allowed to use println! for skip messages per Logging-Guidelines.md.
#[allow(clippy::disallowed_methods)]
#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::io::Write as _;

    fn lima_test_log_path(name: &str) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("target/test-logs/ah-vm-lima");
        std::fs::create_dir_all(&dir).expect("create Lima test log directory");
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock before epoch")
            .as_nanos();
        let path = dir.join(format!("{name}-{}-{nanos}.log", std::process::id()));
        let mut log = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .expect("create unique Lima test log");
        writeln!(log, "test started").expect("initialize Lima test log");
        path
    }

    fn append_lima_test_log(path: &Path, body: impl AsRef<str>) {
        let mut log = OpenOptions::new()
            .append(true)
            .open(path)
            .expect("open Lima test log for append");
        writeln!(log, "{}", body.as_ref()).expect("append Lima test log");
    }

    struct EnvVarGuard {
        key: &'static str,
        old: Option<OsString>,
    }

    impl EnvVarGuard {
        fn set(key: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
            let old = std::env::var_os(key);
            std::env::set_var(key, value);
            Self { key, old }
        }
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            match &self.old {
                Some(value) => std::env::set_var(self.key, value),
                None => std::env::remove_var(self.key),
            }
        }
    }

    /// Verify that [`parse_lima_status`] correctly maps all known Lima status
    /// strings and handles unknown values.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_lima_status() {
        assert_eq!(parse_lima_status("Running"), VmState::Running);
        assert_eq!(parse_lima_status("Stopped"), VmState::Stopped);
        assert_eq!(parse_lima_status("Starting"), VmState::Starting);
        assert_eq!(parse_lima_status("Broken"), VmState::Error);
        // Unknown statuses map to Error.
        assert_eq!(parse_lima_status("SomeUnknownState"), VmState::Error);
        assert_eq!(parse_lima_status(""), VmState::Error);
    }

    #[test]
    #[serial_test::serial(env, lima_image_import_env)]
    fn lima_image_inventory_and_probe_propagate_store_errors() {
        let _env = crate::test_env::EnvSnapshot::take();
        let log_path = lima_test_log_path("lima-image-inventory-fails-closed");
        let temp = tempfile::tempdir().expect("create Lima inventory fixture");
        let invalid_store = temp.path().join("images");
        std::fs::write(&invalid_store, b"not a directory")
            .expect("create invalid Lima image-store fixture");
        let _images_dir = EnvVarGuard::set("AH_LIMA_IMAGES_DIR", &invalid_store);
        let orch = LimaOrchestrator {
            limactl_path: "/nonexistent/limactl".to_string(),
        };

        let inventory_error = orch
            .list_images()
            .expect_err("failed Lima inventory must not become a partial list");
        let probe_error = orch
            .image_exists("ah-project-image")
            .expect_err("failed Lima probe must not become authoritative absence");
        append_lima_test_log(
            &log_path,
            format!("inventory_error={inventory_error:#}\nprobe_error={probe_error:#}"),
        );
        let log_size = std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0);
        assert!(
            matches!(inventory_error, VmError::Io(_)) && matches!(probe_error, VmError::Io(_)),
            "Lima inventory uncertainty must remain an I/O error; log={} ({log_size} bytes)",
            log_path.display()
        );
    }

    /// Verify that [`LimaOrchestrator::parse_list_json`] correctly parses
    /// NDJSON output from `limactl list --json`.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_list_json() {
        // We cannot construct LimaOrchestrator without limactl, so we test
        // the parsing logic by constructing one with a dummy path and calling
        // parse_list_json directly.
        let orch = LimaOrchestrator {
            limactl_path: "/nonexistent/limactl".to_string(),
        };

        // Simulate NDJSON output with two VMs.
        let ndjson = concat!(
            r#"{"name":"default","status":"Running","dir":"/Users/test/.lima/default","arch":"aarch64","sshLocalPort":60022}"#,
            "\n",
            r#"{"name":"test-vm","status":"Stopped","dir":"/Users/test/.lima/test-vm","arch":"x86_64"}"#,
            "\n",
        );

        let vms = orch.parse_list_json(ndjson.as_bytes()).unwrap();
        assert_eq!(vms.len(), 2);

        // First VM: running with SSH.
        assert_eq!(vms[0].id, "default");
        assert_eq!(vms[0].name, "default");
        assert_eq!(vms[0].state, VmState::Running);
        assert_eq!(vms[0].arch.as_deref(), Some("aarch64"));
        assert_eq!(vms[0].os.as_deref(), Some("linux"));
        let ssh = vms[0].ssh_endpoint.as_ref().expect("running VM should have SSH endpoint");
        assert_eq!(ssh.host, "127.0.0.1");
        assert_eq!(ssh.port, 60022);

        // Second VM: stopped, no SSH.
        assert_eq!(vms[1].id, "test-vm");
        assert_eq!(vms[1].state, VmState::Stopped);
        assert_eq!(vms[1].arch.as_deref(), Some("x86_64"));
        assert!(vms[1].ssh_endpoint.is_none());
    }

    /// Verify that [`LimaOrchestrator::parse_list_json`] handles empty output
    /// (no VMs) gracefully.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_list_json_empty() {
        let orch = LimaOrchestrator {
            limactl_path: "/nonexistent/limactl".to_string(),
        };

        let vms = orch.parse_list_json(b"").unwrap();
        assert!(vms.is_empty());

        // Also handle whitespace-only output.
        let vms = orch.parse_list_json(b"\n\n").unwrap();
        assert!(vms.is_empty());
    }

    /// Verify that [`LimaOrchestrator::parse_list_json`] returns an error
    /// for malformed JSON.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_list_json_invalid() {
        let orch = LimaOrchestrator {
            limactl_path: "/nonexistent/limactl".to_string(),
        };

        let result = orch.parse_list_json(b"not valid json");
        assert!(result.is_err());
    }

    /// Verify that [`LimaOrchestrator::parse_ssh_config`] correctly parses
    /// OpenSSH config format output from `limactl show-ssh`.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_ssh_config() {
        let config_text = b"Host default\n\
            \x20 HostName 127.0.0.1\n\
            \x20 Port 60022\n\
            \x20 User johndoe\n\
            \x20 IdentityFile \"/Users/johndoe/.lima/_config/user\"\n\
            \x20 StrictHostKeyChecking no\n\
            \x20 UserKnownHostsFile /dev/null\n";

        let config = LimaOrchestrator::parse_ssh_config(config_text);
        assert_eq!(config.hostname, "127.0.0.1");
        assert_eq!(config.port, 60022);
        assert_eq!(config.user, "johndoe");
        assert_eq!(
            config.identity_file.as_deref(),
            Some("/Users/johndoe/.lima/_config/user")
        );
    }

    /// Verify that [`LimaOrchestrator::parse_ssh_config`] handles empty input.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_ssh_config_empty() {
        let config = LimaOrchestrator::parse_ssh_config(b"");
        assert!(config.hostname.is_empty());
        assert_eq!(config.port, 0);
        assert!(config.user.is_empty());
        assert!(config.identity_file.is_none());
    }

    /// Verify that [`shell_escape`] properly escapes strings for shell use.
    #[test]
    #[serial_test::parallel(env)]
    fn test_shell_escape() {
        assert_eq!(shell_escape("hello"), "'hello'");
        assert_eq!(shell_escape("it's"), r"'it'\''s'");
        assert_eq!(shell_escape(""), "''");
        assert_eq!(shell_escape("a b c"), "'a b c'");
        assert_eq!(shell_escape("$HOME"), "'$HOME'");
    }

    /// Verify that wrapped Lima commands pass env after user switching.
    #[test]
    #[serial_test::parallel(env)]
    fn test_build_shell_command_with_env_and_user() {
        let opts = ExecOptions {
            env: std::collections::HashMap::from([("AH_NIX_DEVSHELL", "ci")]),
            user: Some("agent"),
            ..ExecOptions::default()
        };
        let cmd = build_shell_command(&["/tmp/script.sh"], &opts);
        assert_eq!(
            cmd,
            "sudo -u 'agent' -- env 'AH_NIX_DEVSHELL=ci' '/tmp/script.sh'"
        );
    }

    /// Verify that [`whoami_or_default`] returns a non-empty string.
    #[test]
    #[serial_test::parallel(env)]
    fn test_whoami_or_default() {
        let user = whoami_or_default();
        assert!(
            !user.is_empty(),
            "whoami_or_default should return a non-empty string"
        );
    }

    /// Verify the well-known templates list contains expected entries.
    #[test]
    #[serial_test::parallel(env)]
    fn test_well_known_templates() {
        assert!(WELL_KNOWN_TEMPLATES.contains(&"default"));
        assert!(WELL_KNOWN_TEMPLATES.contains(&"ubuntu"));
        assert!(WELL_KNOWN_TEMPLATES.contains(&"alpine"));
    }

    /// Verify that [`LimaOrchestrator`] satisfies `Send + Sync`.
    #[test]
    #[serial_test::parallel(env)]
    fn test_lima_orchestrator_is_send_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<LimaOrchestrator>();
    }

    /// M30: verify `list_snapshots` reads the snapshot dir layout populated by
    /// `snapshot`. Use a per-test tmp dir via the AH_VM_LIMA_SNAPSHOT_DIR env
    /// override so we don't touch the real `~/.cache/ah-vm`.
    #[test]
    #[serial_test::serial(env)]
    fn test_lima_snapshot_dir_layout() {
        let _env = crate::test_env::EnvSnapshot::take();
        let tmp = std::env::temp_dir().join(format!(
            "ah-vm-lima-snap-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        // Resolve under the override.
        std::env::set_var("AH_VM_LIMA_SNAPSHOT_DIR", &tmp);
        let d = lima_snapshot_dir("myvm").unwrap();
        assert!(d.starts_with(&tmp));
        assert_eq!(d.file_name().and_then(|s| s.to_str()), Some("myvm"));
        std::env::remove_var("AH_VM_LIMA_SNAPSHOT_DIR");
        // Clean up.
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// M30: verify snapshot-record JSON round-trips correctly.
    #[test]
    #[serial_test::parallel(env)]
    fn test_lima_snapshot_record_roundtrip() {
        let rec = LimaSnapshotRecord {
            vm: "myvm".to_string(),
            name: "clean".to_string(),
            template: "ubuntu".to_string(),
            cpus: Some(4),
            memory_mb: Some(4096),
            disk_gb: Some(50),
            lima_dir: "/tmp/lima/myvm".to_string(),
        };
        let json = serde_json::to_string(&rec).unwrap();
        let parsed: LimaSnapshotRecord = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.vm, rec.vm);
        assert_eq!(parsed.template, "ubuntu");
        assert_eq!(parsed.cpus, Some(4));
    }

    /// Unique per-test temp directory helper.
    fn unique_tmp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "ah-vm-lima-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// `import_image` stores the qcow2 under the alias, and `resolve_image_path`
    /// / `list_images` then find it. Mirrors the QEMU import/resolve test.
    #[test]
    #[serial_test::serial(env, lima_image_import_env)]
    fn test_lima_import_and_resolve_image() {
        let _env = crate::test_env::EnvSnapshot::take();
        let log_path = lima_test_log_path("lima-import-resolve-replace");
        let root = unique_tmp_dir("import");
        let images_dir = root.join("images");
        let _images_guard = EnvVarGuard::set("AH_LIMA_IMAGES_DIR", &images_dir);

        let orch = LimaOrchestrator {
            limactl_path: "/nonexistent/limactl".to_string(),
        };

        // Fixture source qcow2 lives OUTSIDE the image store.
        let source = root.join("fixture-src.qcow2");
        std::fs::write(&source, b"fake qcow2 fixture").unwrap();

        let alias =
            orch.import_image(&source, "ah-linux-nixos-base").expect("import qcow2 fixture");
        assert_eq!(alias, "ah-linux-nixos-base");

        let resolved =
            orch.resolve_image_path("ah-linux-nixos-base").expect("alias should resolve");
        assert_eq!(
            std::fs::read(&resolved).expect("read imported image"),
            b"fake qcow2 fixture",
            "import must copy the source into the Lima image store"
        );

        let images = orch.list_images().expect("list images");
        assert!(
            images.iter().any(|i| i == "ah-linux-nixos-base"),
            "list_images must contain the imported alias, got: {images:?}"
        );

        // Re-importing the same alias must fail with AlreadyExists.
        assert!(matches!(
            orch.import_image(&source, "ah-linux-nixos-base"),
            Err(VmError::AlreadyExists(_))
        ));

        let replacement = root.join("fixture-replacement.qcow2");
        std::fs::write(&replacement, b"replacement qcow2 fixture").unwrap();
        orch.import_image_replacing(&replacement, "ah-linux-nixos-base")
            .expect("replace existing Lima alias");
        assert_eq!(
            std::fs::read(&resolved).expect("read replaced image"),
            b"replacement qcow2 fixture",
            "replacement must atomically publish the new bytes"
        );
        append_lima_test_log(
            &log_path,
            format!("resolved={}\nimages={images:?}", resolved.display()),
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env, lima_image_import_env)]
    fn lima_failed_import_replace_preserves_old_bytes_and_cleans_staging() {
        let _env = crate::test_env::EnvSnapshot::take();

        let log_path = lima_test_log_path("lima-import-failed-replace-preserves-old");
        let root = unique_tmp_dir("failed-replace");
        let images_dir = root.join("images");
        let bin_dir = root.join("bin");
        std::fs::create_dir_all(&bin_dir).expect("create fake qemu-img bin dir");
        let _images_guard = EnvVarGuard::set("AH_LIMA_IMAGES_DIR", &images_dir);
        let fake_qemu_img = bin_dir.join("qemu-img");
        ah_test_process_tree::write_executable(
            &fake_qemu_img,
            r#"#!/bin/sh
set -eu
dest=""
for arg in "$@"; do dest="$arg"; done
printf 'partial replacement bytes' > "$dest"
printf 'attempted=%s\n' "$dest" >> "$AH_FAKE_LIMA_QEMU_IMG_LOG"
echo 'synthetic Lima conversion failure' >&2
exit 19
"#,
        )
        .expect("write fake qemu-img");
        let mut path_entries = vec![bin_dir];
        if let Some(original_path) = std::env::var_os("PATH") {
            path_entries.extend(std::env::split_paths(&original_path));
        }
        let _path_guard = EnvVarGuard::set(
            "PATH",
            std::env::join_paths(path_entries).expect("join PATH entries"),
        );
        let _log_guard = EnvVarGuard::set("AH_FAKE_LIMA_QEMU_IMG_LOG", &log_path);

        let old_source = root.join("old.qcow2");
        let failing_source = root.join("replacement.raw");
        std::fs::write(&old_source, b"old Lima image survives failure").expect("write old image");
        std::fs::write(&failing_source, b"raw replacement").expect("write raw image");
        let orch = LimaOrchestrator {
            limactl_path: "/nonexistent/limactl".to_string(),
        };
        orch.import_image(&old_source, "ah-base").expect("seed old alias");
        let dest = images_dir.join("ah-base.qcow2");
        let old_bytes = std::fs::read(&dest).expect("read old alias");

        let error = orch
            .import_image_replacing(&failing_source, "ah-base")
            .expect_err("failed conversion must abort replacement");
        append_lima_test_log(&log_path, format!("error={error}"));
        assert!(
            error.to_string().contains("synthetic Lima conversion failure"),
            "unexpected error: {error}; log={}",
            log_path.display()
        );
        assert_eq!(
            std::fs::read(&dest).expect("read alias after failure"),
            old_bytes
        );
        assert!(
            !images_dir.join("ah-base.qcow2.importing").exists(),
            "failed replacement must clean staging residue; log={}",
            log_path.display()
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    #[serial_test::serial(env, lima_image_import_env)]
    fn lima_import_replace_waits_for_alias_lock_and_cleans_stale_staging() {
        let _env = crate::test_env::EnvSnapshot::take();
        let log_path = lima_test_log_path("lima-import-replace-alias-lock");
        let root = unique_tmp_dir("replace-lock");
        let images_dir = root.join("images");
        let _images_guard = EnvVarGuard::set("AH_LIMA_IMAGES_DIR", &images_dir);
        let old_source = root.join("old.qcow2");
        let new_source = root.join("new.qcow2");
        std::fs::write(&old_source, b"old Lima image").expect("write old source");
        std::fs::write(&new_source, b"new Lima image").expect("write new source");
        let orch = std::sync::Arc::new(LimaOrchestrator {
            limactl_path: "/nonexistent/limactl".to_string(),
        });
        orch.import_image(&old_source, "ah-base").expect("seed old alias");
        let dest = images_dir.join("ah-base.qcow2");
        let stale_staging = images_dir.join("ah-base.qcow2.importing");
        std::fs::write(&stale_staging, b"stale partial bytes").expect("seed stale staging");
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(images_dir.join("ah-base.qcow2.lock"))
            .expect("open Lima alias lock");
        lock.lock_exclusive().expect("hold Lima alias lock");

        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let worker_orch = std::sync::Arc::clone(&orch);
        let worker = std::thread::spawn(move || {
            started_tx.send(()).expect("signal worker start");
            let result = worker_orch.import_image_replacing(&new_source, "ah-base");
            done_tx.send(result).expect("send replacement result");
        });
        started_rx.recv().expect("worker started");
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(
            done_rx.try_recv().is_err(),
            "replacement must wait while the alias lock is held"
        );
        assert_eq!(
            std::fs::read(&dest).expect("read old alias"),
            b"old Lima image"
        );
        assert_eq!(
            std::fs::read(&stale_staging).expect("read staging while lock held"),
            b"stale partial bytes",
            "a waiting writer must not touch staging before acquiring the lock"
        );
        drop(lock);

        done_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("replacement completed after unlock")
            .expect("replacement succeeded after unlock");
        worker.join().expect("replacement worker did not panic");
        append_lima_test_log(&log_path, "replacement completed after alias unlock");
        assert_eq!(
            std::fs::read(&dest).expect("read new alias"),
            b"new Lima image"
        );
        assert!(
            !stale_staging.exists(),
            "stale staging must be removed under the lock"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env, lima_image_import_env)]
    fn lima_import_rejects_symlink_alias_lock_without_path_escape() {
        use std::os::unix::fs::symlink;
        let _env = crate::test_env::EnvSnapshot::take();

        let log_path = lima_test_log_path("lima-import-symlink-alias-lock");
        let root = unique_tmp_dir("symlink-lock");
        let images_dir = root.join("images");
        let source = root.join("source.qcow2");
        let outside_lock = root.join("outside.lock");
        std::fs::create_dir_all(&images_dir).expect("create Lima image store");
        std::fs::write(&source, b"safe imported image").expect("write source image");
        std::fs::write(&outside_lock, b"outside lock remains unchanged")
            .expect("write outside lock");
        let _images_guard = EnvVarGuard::set("AH_LIMA_IMAGES_DIR", &images_dir);
        let lock_path = images_dir.join("ah-base.qcow2.lock");
        symlink(&outside_lock, &lock_path).expect("create alias lock symlink");
        let orch = LimaOrchestrator {
            limactl_path: "/nonexistent/limactl".to_string(),
        };

        let error = orch
            .import_image(&source, "ah-base")
            .expect_err("symbolic-link lock must be rejected");
        let message = error.to_string();
        let outside_bytes = std::fs::read(&outside_lock).expect("read outside lock");
        let destination = images_dir.join("ah-base.qcow2");
        append_lima_test_log(
            &log_path,
            format!(
                "error={message}\noutside_bytes={outside_bytes:?}\ndestination_exists={}",
                destination.exists()
            ),
        );

        assert!(
            message.contains("lock path must not be a symbolic link"),
            "unexpected lock rejection: {message}; log={}",
            log_path.display()
        );
        assert_eq!(outside_bytes, b"outside lock remains unchanged");
        assert!(
            !destination.exists(),
            "a rejected lock path must not publish an alias; log={}",
            log_path.display()
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    #[serial_test::serial(env, lima_image_import_env)]
    fn lima_import_replace_never_exposes_partial_bytes_to_readers() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        let _env = crate::test_env::EnvSnapshot::take();

        let log_path = lima_test_log_path("lima-import-replace-reader-atomicity");
        let root = unique_tmp_dir("replace-reader");
        let images_dir = root.join("images");
        let _images_guard = EnvVarGuard::set("AH_LIMA_IMAGES_DIR", &images_dir);
        let old_bytes = vec![0x35; 1024 * 1024];
        let new_bytes = vec![0xca; 1024 * 1024];
        let old_source = root.join("old.qcow2");
        let new_source = root.join("new.qcow2");
        std::fs::write(&old_source, &old_bytes).expect("write old source");
        std::fs::write(&new_source, &new_bytes).expect("write new source");
        let orch = std::sync::Arc::new(LimaOrchestrator {
            limactl_path: "/nonexistent/limactl".to_string(),
        });
        orch.import_image(&old_source, "ah-base").expect("seed old alias");
        let dest = images_dir.join("ah-base.qcow2");

        let running = std::sync::Arc::new(AtomicBool::new(true));
        let reads = std::sync::Arc::new(AtomicUsize::new(0));
        let reader_running = std::sync::Arc::clone(&running);
        let reader_reads = std::sync::Arc::clone(&reads);
        let reader_old = old_bytes.clone();
        let reader_new = new_bytes.clone();
        let reader = std::thread::spawn(move || {
            while reader_running.load(Ordering::Acquire) {
                let observed =
                    std::fs::read(&dest).expect("read Lima image alias during replacement");
                assert!(
                    observed == reader_old || observed == reader_new,
                    "reader observed a partial or mixed Lima image: {} bytes",
                    observed.len()
                );
                reader_reads.fetch_add(1, Ordering::Relaxed);
            }
        });

        for iteration in 0..8 {
            let source = if iteration % 2 == 0 {
                &new_source
            } else {
                &old_source
            };
            orch.import_image_replacing(source, "ah-base")
                .expect("replace Lima image while reader is active");
        }
        running.store(false, Ordering::Release);
        reader.join().expect("Lima reader thread did not panic");
        let observed_reads = reads.load(Ordering::Relaxed);
        append_lima_test_log(&log_path, format!("complete_reads={observed_reads}"));
        assert!(
            observed_reads > 0,
            "reader must inspect the Lima alias while replacements run; log={}",
            log_path.display()
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env, lima_image_import_env)]
    fn lima_import_removes_dangling_staging_symlink_without_path_escape() {
        use std::os::unix::fs::symlink;
        let _env = crate::test_env::EnvSnapshot::take();

        let log_path = lima_test_log_path("lima-import-dangling-staging-symlink");
        let root = unique_tmp_dir("staging-symlink");
        let images_dir = root.join("images");
        let outside_target = root.join("outside-store.qcow2");
        let source = root.join("source.qcow2");
        std::fs::create_dir_all(&images_dir).expect("create Lima image store");
        std::fs::write(&source, b"safe imported image").expect("write source image");
        let _images_guard = EnvVarGuard::set("AH_LIMA_IMAGES_DIR", &images_dir);
        let staging = images_dir.join("ah-base.qcow2.importing");
        symlink(&outside_target, &staging).expect("create dangling staging symlink");
        let orch = LimaOrchestrator {
            limactl_path: "/nonexistent/limactl".to_string(),
        };

        orch.import_image(&source, "ah-base")
            .expect("import must safely replace stale staging symlink");
        append_lima_test_log(
            &log_path,
            format!(
                "staging_exists={}\noutside_exists={}",
                staging.exists(),
                outside_target.exists()
            ),
        );
        assert!(
            !outside_target.exists(),
            "import must not follow a staging symlink outside the image store; log={}",
            log_path.display()
        );
        assert!(
            std::fs::symlink_metadata(&staging).is_err(),
            "staging symlink must be removed; log={}",
            log_path.display()
        );
        assert_eq!(
            std::fs::read(images_dir.join("ah-base.qcow2")).expect("read imported alias"),
            b"safe imported image"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The pure YAML synthesis function produces valid Lima YAML with an
    /// `images:` block carrying the qcow2 location + arch and the ssh user.
    #[test]
    #[serial_test::parallel(env)]
    fn test_lima_yaml_for_disk_contains_images_block() {
        let yaml = lima_yaml_for_disk(
            Path::new("/store/ah-linux-nixos-base.qcow2"),
            "aarch64",
            "agent",
        );

        // Output must parse as YAML.
        let value: serde_yaml::Value =
            serde_yaml::from_str(&yaml).expect("synthesized YAML parses");

        let images = value
            .get("images")
            .and_then(|v| v.as_sequence())
            .expect("images must be a sequence");
        assert_eq!(images.len(), 1, "exactly one image entry");
        let first = &images[0];
        assert_eq!(
            first.get("location").and_then(|v| v.as_str()),
            Some("/store/ah-linux-nixos-base.qcow2")
        );
        assert_eq!(first.get("arch").and_then(|v| v.as_str()), Some("aarch64"));

        assert_eq!(
            value.get("user").and_then(|u| u.get("name")).and_then(|v| v.as_str()),
            Some("agent"),
            "ssh user must be surfaced as user.name"
        );
        assert_eq!(
            value
                .get("ssh")
                .and_then(|s| s.get("loadDotSSHPubKeys"))
                .and_then(|v| v.as_bool()),
            Some(true)
        );
        // No writable host mounts for M0.
        assert!(
            value
                .get("mounts")
                .and_then(|m| m.as_sequence())
                .map(|s| s.is_empty())
                .unwrap_or(false),
            "mounts must be an empty sequence"
        );
    }

    // -----------------------------------------------------------------------
    // Another instance being created or deleted concurrently
    // -----------------------------------------------------------------------

    /// Stderr of `limactl delete --force ah-test-exec-...` (Lima 2.1.1) when
    /// the file-transfer test deleted its own instance at the same moment,
    /// from the failure recorded in
    /// `issues/2026-10-26-ah-vm-lima-integration-tests-delete-fails-while-another-test-deletes-its-instance.org`.
    /// The messages are verbatim; that record elided the timestamps, so the
    /// `time=` fields here are placeholders.
    const DELETE_RACE_STDERR: &str = concat!(
        r#"time="2026-10-26T12:00:00+02:00" level=info msg="Deleted \"ah-test-exec-87160-1793049593254\" (\"/Users/zahary/.lima/ah-test-exec-87160-1793049593254\")""#,
        "\n",
        r#"time="2026-10-26T12:00:00+02:00" level=fatal msg="open /Users/zahary/.lima/ah-test-xfer-87160-1793049593254/lima.yaml: no such file or directory""#,
        "\n",
    );

    /// Verbatim stderr of `limactl list --json` (Lima 2.1.1) while another
    /// instance directory has no `lima.yaml`.
    const LIST_RACE_STDERR: &str = concat!(
        r#"time="2026-10-27T00:05:28+02:00" level=warning msg="The directory \"/Users/u/.lima\" does not look like a valid Lima directory: stat /Users/u/.lima/churn/lima.yaml: no such file or directory""#,
        "\n",
        r#"time="2026-10-27T00:05:28+02:00" level=fatal msg="unable to load instance churn: open /Users/u/.lima/churn/lima.yaml: no such file or directory""#,
        "\n",
    );

    /// The churn signature matches the fatal "missing `lima.yaml`" of
    /// *another* instance, and nothing else: not the command's own instance
    /// (a `stop`/`start` of a missing instance fails with the same message),
    /// not a warning, and not any other fatal error.
    #[test]
    #[serial_test::parallel(env)]
    fn concurrent_instance_churn_signature_is_specific() {
        assert!(is_concurrent_instance_churn(
            DELETE_RACE_STDERR,
            Some("ah-test-exec-87160-1793049593254")
        ));
        assert!(is_concurrent_instance_churn(LIST_RACE_STDERR, None));

        // The missing `lima.yaml` belongs to the instance the command targets.
        assert!(!is_concurrent_instance_churn(
            DELETE_RACE_STDERR,
            Some("ah-test-xfer-87160-1793049593254")
        ));
        assert!(!is_concurrent_instance_churn(
            LIST_RACE_STDERR,
            Some("churn")
        ));

        // Only the warning line mentions the missing file.
        let warning_only = LIST_RACE_STDERR.lines().next().unwrap_or_default();
        assert!(!is_concurrent_instance_churn(warning_only, None));

        // Unrelated fatal errors.
        assert!(!is_concurrent_instance_churn(
            r#"time="x" level=fatal msg="failed to delete instance \"vm\": instance is protected to prohibit accidental removal (Hint: use `limactl unprotect`)""#,
            Some("vm")
        ));
        assert!(!is_concurrent_instance_churn(
            r#"time="x" level=fatal msg="open /Users/u/.lima/_config/networks.yaml: no such file or directory""#,
            None
        ));
        assert!(!is_concurrent_instance_churn("", None));
    }

    /// A private Lima home driven by the real `limactl` from `$PATH`.
    ///
    /// No mock is involved: [`LimaOrchestrator`] runs `limactl` through a
    /// two-line shell wrapper that only sets `LIMA_HOME` to a temporary
    /// directory and `exec`s the real binary. That keeps the test away from
    /// the user's `~/.lima` (this host may be shared, and its instances must
    /// not be touched) without mutating the test process's environment, which
    /// other tests read concurrently. The instances are hand-written
    /// `lima.yaml` files that are never started, so no VM is booted.
    struct PrivateLimaHome {
        dir: tempfile::TempDir,
        orch: LimaOrchestrator,
    }

    impl PrivateLimaHome {
        /// `None` when `limactl` is not installed (Lima is a macOS backend; the
        /// Linux dev shell does not provide it).
        fn new() -> Option<Self> {
            let limactl = std::env::var_os("PATH").and_then(|path| {
                std::env::split_paths(&path)
                    .map(|dir| dir.join("limactl"))
                    .find(|candidate| candidate.is_file())
            })?;
            let dir = tempfile::Builder::new()
                .prefix("ah-lima-home-")
                .tempdir()
                .expect("create private LIMA_HOME");
            let wrapper = dir.path().join("limactl-private-home");
            std::fs::write(
                &wrapper,
                format!(
                    "#!/bin/sh\nprintf 'x\\n' >> '{}'\nLIMA_HOME='{}' exec '{}' \"$@\"\n",
                    dir.path().join("limactl-calls").display(),
                    dir.path().join("home").display(),
                    limactl.display()
                ),
            )
            .expect("write limactl wrapper");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755))
                    .expect("make limactl wrapper executable");
            }
            std::fs::create_dir_all(dir.path().join("home")).expect("create LIMA_HOME");
            let orch = LimaOrchestrator {
                limactl_path: wrapper.to_string_lossy().into_owned(),
            };
            Some(Self { dir, orch })
        }

        /// How many times the wrapper ran `limactl`, which is exactly one per
        /// `run_limactl`. This is the structural form of "did it retry?": the
        /// churn loop runs one `limactl` per iteration, so the count *is* the
        /// iteration count, measured instead of inferred from a clock.
        fn limactl_calls(&self) -> usize {
            std::fs::read_to_string(self.dir.path().join("limactl-calls"))
                .map_or(0, |log| log.lines().count())
        }

        fn instance_dir(&self, name: &str) -> PathBuf {
            self.dir.path().join("home").join(name)
        }

        /// Write a minimal, never-started instance that `limactl` lists as
        /// `Stopped` and can delete.
        fn add_stopped_instance(&self, name: &str) {
            let dir = self.instance_dir(name);
            std::fs::create_dir_all(&dir).expect("create instance directory");
            std::fs::write(
                dir.join("lima.yaml"),
                "images:\n- location: /nonexistent/ah-test-disk.img\n",
            )
            .expect("write instance lima.yaml");
        }

        /// An instance directory without `lima.yaml`: what another `limactl`
        /// process leaves while it is deleting (or creating) that instance.
        fn add_instance_mid_churn(&self, name: &str) -> PathBuf {
            let dir = self.instance_dir(name);
            std::fs::create_dir_all(&dir).expect("create half-deleted instance directory");
            dir
        }

        /// Whether this `limactl` aborts on another instance's missing
        /// `lima.yaml` (Lima <= 2.1). Lima >= 2.2 skips such instances, so
        /// the retry path cannot be reached with it.
        fn limactl_fails_on_churn(&self) -> bool {
            let output = self.orch.run_limactl(&["list", "--json"]).expect("run limactl list");
            !output.status.success()
                && is_concurrent_instance_churn(&String::from_utf8_lossy(&output.stderr), None)
        }
    }

    /// The race from the issue: `limactl delete` removes this VM, then fails
    /// in its network reconcile because another instance is half-deleted.
    /// `delete_instance` must report success once the instance is confirmed
    /// gone, after waiting out the other deletion -- it must not fail, and it
    /// must not report success while the instance still exists.
    #[test]
    #[serial_test::parallel(env)]
    fn lima_delete_tolerates_another_instance_being_deleted_concurrently() {
        let Some(home) = PrivateLimaHome::new() else {
            println!("SKIP: limactl not found in PATH");
            return;
        };
        let own = "ah-own".to_string();
        home.add_stopped_instance(&own);
        assert_eq!(
            home.orch.get_vm(&own).expect("list the fixture instance").state,
            VmState::Stopped
        );

        let other = home.add_instance_mid_churn("ah-other-being-deleted");
        let races = home.limactl_fails_on_churn();

        // The other deletion completes a little later.
        let finish_other_deletion = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(1500));
            std::fs::remove_dir(&other).expect("finish the other instance's deletion");
        });
        let started = Instant::now();
        let result = home.orch.delete_instance(&own, true, INSTANCE_CHURN_RETRY);
        let elapsed = started.elapsed();
        finish_other_deletion.join().expect("join the other deletion");

        result.expect("deleting this VM must not fail because another VM is being deleted");
        assert!(
            !home.instance_dir(&own).exists(),
            "the instance directory must be gone after a successful delete"
        );
        assert!(
            matches!(home.orch.get_vm(&own), Err(VmError::NotFound(_))),
            "the deleted instance must no longer be listed"
        );
        if races {
            // With Lima <= 2.1 the delete can only be confirmed once the
            // other instance's directory is gone.
            assert!(
                elapsed >= Duration::from_millis(1500),
                "success must wait for the listing to become readable; took {elapsed:?}"
            );
        }
    }

    /// The retry is bounded, and a `limactl list` that keeps failing is an
    /// error -- never an empty inventory, which callers would read as "every
    /// VM is gone" (the old `get_vm` did, and a cleanup guard then skipped
    /// deleting the VM it owned).
    #[test]
    #[serial_test::parallel(env)]
    fn lima_list_failure_is_an_error_after_the_bounded_retry() {
        let Some(home) = PrivateLimaHome::new() else {
            println!("SKIP: limactl not found in PATH");
            return;
        };
        home.add_stopped_instance("ah-listed");
        home.add_instance_mid_churn("ah-stuck-without-yaml");
        let races = home.limactl_fails_on_churn();

        let policy = InstanceChurnRetry {
            budget: Duration::from_millis(600),
            initial_delay: Duration::from_millis(50),
            max_delay: Duration::from_millis(200),
        };
        let started = Instant::now();
        let listed = home.orch.retry_through_instance_churn(
            policy,
            &["list", "--json"],
            None,
            |output| home.orch.parse_list_json(&output.stdout),
            || Ok(None),
        );
        let elapsed = started.elapsed();

        if races {
            let error = listed.expect_err("a persistently failing list must be an error");
            assert!(
                error.to_string().contains("lima.yaml: no such file or directory"),
                "the error must carry limactl's stderr: {error}"
            );
            assert!(
                elapsed >= Duration::from_millis(300) && elapsed < Duration::from_secs(10),
                "the retry must run, and stop at its budget; took {elapsed:?}"
            );
        } else {
            // Lima >= 2.2 lists the incomplete instance as Broken.
            let vms = listed.expect("Lima >= 2.2 lists around an incomplete instance");
            assert!(vms.iter().any(|vm| vm.id == "ah-listed"), "listed: {vms:?}");
        }
    }

    /// A failure that is not churn is reported at once, not retried: `stop`
    /// of an instance that does not exist names that instance's own missing
    /// `lima.yaml`.
    #[test]
    #[serial_test::parallel(env)]
    fn lima_own_missing_instance_is_not_retried() {
        let Some(home) = PrivateLimaHome::new() else {
            println!("SKIP: limactl not found in PATH");
            return;
        };
        let result = home.orch.retry_through_instance_churn(
            INSTANCE_CHURN_RETRY,
            &["stop", "--force", "ah-absent"],
            Some("ah-absent"),
            |_| Ok(()),
            || Ok(None),
        );
        assert!(
            matches!(result, Err(VmError::OperationFailed(_))),
            "stopping a missing instance must fail: {result:?}"
        );
        // Counted, not timed. This asserted `elapsed <
        // INSTANCE_CHURN_RETRY.initial_delay * 20` -- 2 s -- and failed twice
        // on CI's darwin runner at 2.133s and 2.047s, the second only 2.4%
        // over. A retry costs one `initial_delay` sleep, 100 ms, so 2 s was
        // never measuring retries: it was measuring how long one `limactl`
        // takes, which on a loaded host is itself about two seconds. The churn
        // loop runs exactly one `limactl` per iteration, so the invocation
        // count is the iteration count and says what the test means directly,
        // at any host speed.
        assert_eq!(
            home.limactl_calls(),
            1,
            "a non-churn failure must not be retried: limactl ran {} times",
            home.limactl_calls()
        );
    }

    /// Set `path`'s modification time to `when`.
    fn set_mtime(path: &Path, when: std::time::SystemTime) {
        File::options()
            .write(true)
            .open(path)
            .and_then(|file| file.set_modified(when))
            .expect("set log modification time");
    }

    /// A start failure reports the tails of the host agent log and of every
    /// guest console log the failed start wrote -- bounded in lines and
    /// bytes, with terminal control sequences removed -- and leaves out a log
    /// left over from an earlier boot.
    #[test]
    #[serial_test::parallel(env)]
    fn start_failure_diagnostics_report_fresh_log_tails_only() {
        let dir = tempfile::tempdir().expect("create instance directory");
        let since = std::time::SystemTime::now();

        std::fs::write(
            dir.path().join("ha.stderr.log"),
            "{\"level\":\"info\",\"msg\":\"Waiting for the essential requirement 1 of 2: \\\"ssh\\\"\"}\n",
        )
        .expect("write ha.stderr.log");

        // A console log larger than the byte bound, with more lines than the
        // line bound, ending in ANSI-coloured systemd output.
        let mut console = String::new();
        for index in 0..2000 {
            console.push_str(&format!("[    {index}.000000] early boot line {index}\r\n"));
        }
        console.push_str(
            "[\u{1b}[0;32m  OK  \u{1b}[0m] Started cloud-init-local.service\r\n\
             \u{1b}[0;1;31mA start job is running for cloud-init (9min 58s / no limit)\u{1b}[0m\n",
        );
        std::fs::write(dir.path().join("serialv.log"), &console).expect("write serialv.log");

        // Left over from the previous boot of the instance.
        let stale = dir.path().join("serial.log");
        std::fs::write(&stale, "stale console line from an earlier boot\n")
            .expect("write serial.log");
        set_mtime(&stale, since - Duration::from_secs(3600));

        // A console the guest never wrote to, as in the issue's failures.
        std::fs::write(dir.path().join("serialp.log"), "").expect("write serialp.log");

        // Not a log Lima writes.
        std::fs::write(dir.path().join("lima.yaml"), "images: []\n").expect("write lima.yaml");

        let report = start_failure_diagnostics(dir.path(), since);

        assert!(report.contains("ha.stderr.log ---"), "{report}");
        assert!(
            report.contains("Waiting for the essential requirement 1 of 2"),
            "{report}"
        );
        assert!(report.contains("serialv.log ---"), "{report}");
        assert!(
            report.contains("serialp.log ---\n(empty)"),
            "an empty console is reported as such: {report}"
        );
        assert!(
            report.contains(
                "[  OK  ] Started cloud-init-local.service\nA start job is running for cloud-init (9min 58s / no limit)"
            ),
            "control sequences must be stripped: {report}"
        );
        assert!(
            !report.contains('\u{1b}') && !report.contains('\r'),
            "{report:?}"
        );
        assert!(!report.contains("stale console line"), "{report}");
        assert!(!report.contains("images: []"), "{report}");
        // The last 40 lines: boot lines 1962..=1999 and the two systemd lines.
        assert!(
            !report.contains("early boot line 1961\n"),
            "only the last {START_FAILURE_LOG_TAIL_LINES} console lines are kept: {report}"
        );
        assert!(report.contains("early boot line 1962\n"), "{report}");
        assert!(
            report.len() < 2 * START_FAILURE_LOG_TAIL_BYTES as usize,
            "the report is bounded; got {} bytes",
            report.len()
        );

        // Nothing to report for a directory without fresh logs, or none at all.
        let empty = tempfile::tempdir().expect("create empty instance directory");
        assert_eq!(start_failure_diagnostics(empty.path(), since), "");
        assert_eq!(
            start_failure_diagnostics(&empty.path().join("missing"), since),
            ""
        );
    }

    /// `log_tail` drops the partial first line of a read that starts mid-file
    /// and keeps a short file whole.
    #[test]
    #[serial_test::parallel(env)]
    fn log_tail_drops_partial_first_line() {
        let dir = tempfile::tempdir().expect("create directory");
        let path = dir.path().join("serialv.log");
        std::fs::write(&path, "first-line-is-long\nsecond\nthird\n").expect("write log");
        // The last 15 bytes are "g\nsecond\nthird\n"; the "g" ends a line
        // that began before the read.
        assert_eq!(log_tail(&path, 15, 10).as_deref(), Some("second\nthird"));
        assert_eq!(
            log_tail(&path, 1024, 10).as_deref(),
            Some("first-line-is-long\nsecond\nthird")
        );
        assert_eq!(log_tail(&path, 1024, 1).as_deref(), Some("third"));
        assert_eq!(log_tail(&dir.path().join("absent.log"), 1024, 10), None);
    }

    /// The real `limactl` reports the instance directory through `list`, and
    /// a failed start's error carries the logs found there. Driven through
    /// [`LimaOrchestrator::start_failure`] with the private home's
    /// never-booted fixture instance, so no VM is started; `start_vm` itself
    /// is exercised end to end by `tests/lima_integration.rs`.
    #[test]
    #[serial_test::parallel(env)]
    fn lima_start_failure_error_carries_the_instance_logs() {
        let Some(home) = PrivateLimaHome::new() else {
            println!("SKIP: limactl not found in PATH");
            return;
        };
        let name = "ah-start-fails";
        home.add_stopped_instance(name);
        let since = std::time::SystemTime::now();
        let dir = home.instance_dir(name);
        std::fs::write(dir.join("ha.stderr.log"), "host agent line\n").expect("write ha log");
        std::fs::write(dir.join("serialv.log"), "guest console line\n").expect("write console log");

        let failure = home.orch.start_failure(
            name,
            since,
            VmError::OperationFailed("limactl start exited with exit status: 1: boom".into()),
        );
        assert!(!failure.firmware_stall, "{failure:?}");
        let VmError::OperationFailed(message) = failure.error else {
            panic!("the error kind must be kept: {:?}", failure.error);
        };
        assert!(
            message.starts_with("limactl start exited with exit status: 1: boom\n"),
            "{message}"
        );
        assert!(message.contains("host agent line"), "{message}");
        assert!(message.contains("guest console line"), "{message}");

        // Other error kinds are passed through untouched.
        let not_found =
            home.orch.start_failure(name, since, VmError::NotFound(name.to_string())).error;
        assert!(
            matches!(not_found, VmError::NotFound(ref vm) if vm == name),
            "{not_found:?}"
        );

        // An instance `limactl` does not list contributes nothing.
        let unknown = home
            .orch
            .start_failure(
                "ah-not-listed",
                since,
                VmError::OperationFailed("failed".into()),
            )
            .error;
        assert!(
            matches!(unknown, VmError::OperationFailed(ref m) if m == "failed"),
            "{unknown:?}"
        );
    }

    /// The `limactl start` stderr of the stall, verbatim from the failure in
    /// `tests/lima_integration.rs` on 2026-10-27 (Lima 2.1.1, vz): the host
    /// agent never printed a boot requirement.
    const FIRMWARE_STALL_STDERR: &str = r#"time="2026-10-27T01:36:49+02:00" level=info msg="Using the existing instance \"ah-test-xfer-82934-1793057804372\""
time="2026-10-27T01:36:49+02:00" level=info msg="Starting the instance \"ah-test-xfer-82934-1793057804372\" with internal VM driver \"vz\""
time="2026-10-27T01:36:51+02:00" level=info msg="[hostagent] hostagent socket created at /Users/zahary/.lima/ah-test-xfer-82934-1793057804372/ha.sock"
time="2026-10-27T01:36:51+02:00" level=info msg="[hostagent] Starting VZ (hint: to watch the boot progress, see \"/Users/zahary/.lima/ah-test-xfer-82934-1793057804372/serial*.log\")"
time="2026-10-27T01:36:51+02:00" level=info msg="[hostagent] [VZ] - vm state change: running"
time="2026-10-27T01:46:50+02:00" level=fatal msg="did not receive an event with the \"running\" status""#;

    /// The stall is matched only with every part of its signature: a guest
    /// that got further (a boot requirement was reached, or the console was
    /// written), another failure, another driver, or a console left over
    /// from an earlier boot is not a firmware stall.
    #[test]
    #[serial_test::parallel(env)]
    fn vz_firmware_stall_signature_is_specific() {
        let dir = tempfile::tempdir().expect("create instance directory");
        let since = std::time::SystemTime::now();
        let console = dir.path().join("serialv.log");
        let message = format!("limactl start exited with exit status: 1: {FIRMWARE_STALL_STDERR}");

        // No console at all: the VM did not even get that far, or this is
        // not the vz driver.
        assert!(!is_vz_firmware_stall(&message, dir.path(), since));

        std::fs::write(&console, "").expect("create empty console");
        assert!(is_vz_firmware_stall(&message, dir.path(), since));

        // The host agent reached its boot requirements: the guest booted.
        let booted = message.replace(
            "level=fatal",
            "level=info msg=\"[hostagent] Waiting for the essential requirement 1 of 3: \\\"ssh\\\"\"\ntime=\"x\" level=fatal",
        );
        assert!(!is_vz_firmware_stall(&booted, dir.path(), since));

        // Not the "running" timeout.
        let other = message.replace(
            r#"did not receive an event with the \"running\" status"#,
            "exiting, status={Running:false Degraded:false Exiting:true}",
        );
        assert!(!is_vz_firmware_stall(&other, dir.path(), since));

        // Not a vz VM that started.
        let no_vz = message.replace("[VZ] - vm state change: running", "Starting QEMU");
        assert!(!is_vz_firmware_stall(&no_vz, dir.path(), since));

        // The guest wrote its console.
        std::fs::write(&console, "Ubuntu 25.10 lima-x hvc0\n").expect("write console");
        assert!(!is_vz_firmware_stall(&message, dir.path(), since));

        // An empty console from an earlier boot.
        std::fs::write(&console, "").expect("empty console");
        set_mtime(&console, since - Duration::from_secs(3600));
        assert!(!is_vz_firmware_stall(&message, dir.path(), since));
    }

    /// A scripted stand-in for `limactl` driving `start_vm` through the
    /// firmware stall.
    ///
    /// Mock justification: the stall cannot be produced on demand (it hit a
    /// few percent of real boots), and reproducing it is what
    /// `tests/lima_integration.rs` and its loops do. What this checks is the
    /// orchestration around it -- which `limactl` commands `start_vm` runs,
    /// in what order and how often -- which a recording stand-in shows
    /// exactly. The stand-in emits the verbatim stderr of a real stall and
    /// lays out the instance directory as Lima does; the classification
    /// itself is covered against real files above.
    #[cfg(unix)]
    struct ScriptedLimactl {
        dir: tempfile::TempDir,
        orch: LimaOrchestrator,
    }

    #[cfg(unix)]
    impl ScriptedLimactl {
        /// `start` stalls on its first `stalls` runs; a stall leaves an
        /// empty guest console when `empty_console`, else a written one.
        fn new(stalls: u32, empty_console: bool) -> Self {
            let dir = tempfile::Builder::new()
                .prefix("ah-lima-scripted-")
                .tempdir()
                .expect("create scripted limactl directory");
            let root = dir.path();
            let instance = root.join("ah-stall");
            std::fs::create_dir_all(&instance).expect("create instance directory");
            std::fs::write(root.join("state"), "Stopped").expect("write state");
            std::fs::write(root.join("stderr"), FIRMWARE_STALL_STDERR).expect("write stderr");
            let console = if empty_console {
                ""
            } else {
                "Ubuntu 25.10 lima-x hvc0"
            };
            let script = format!(
                r#"#!/bin/sh
root='{root}'
echo "$*" >> "$root/calls"
case "$1" in
list)
  printf '{{"name":"ah-stall","status":"%s","dir":"%s"}}\n' "$(cat "$root/state")" "$root/ah-stall" ;;
start)
  n=$(grep -c '^start' "$root/calls")
  echo Running > "$root/state"
  if [ "$n" -le {stalls} ]; then
    printf '%s' '{console}' > "$root/ah-stall/serialv.log"
    cat "$root/stderr" >&2
    exit 1
  fi ;;
stop)
  echo Stopped > "$root/state" ;;
*)
  exit 2 ;;
esac
"#,
                root = root.display(),
            );
            let path = root.join("limactl");
            std::fs::write(&path, script).expect("write scripted limactl");
            {
                use std::os::unix::fs::PermissionsExt as _;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
                    .expect("make scripted limactl executable");
            }
            let orch = LimaOrchestrator {
                limactl_path: path.to_string_lossy().into_owned(),
            };
            Self { dir, orch }
        }

        /// The `start` and `stop` commands run, in order.
        fn lifecycle_calls(&self) -> Vec<String> {
            std::fs::read_to_string(self.dir.path().join("calls"))
                .unwrap_or_default()
                .lines()
                .filter(|call| !call.starts_with("list"))
                .map(str::to_owned)
                .collect()
        }
    }

    /// One stall: the VM is force-stopped and booted once more, and the
    /// start succeeds.
    #[test]
    #[serial_test::parallel(env)]
    #[cfg(unix)]
    fn lima_start_recovers_from_one_firmware_stall() {
        let limactl = ScriptedLimactl::new(1, true);
        limactl
            .orch
            .start_vm(&"ah-stall".to_string())
            .expect("the second boot succeeds");
        assert_eq!(
            limactl.lifecycle_calls(),
            [
                "start --tty=false ah-stall",
                "stop --force ah-stall",
                "start --tty=false ah-stall"
            ]
        );
    }

    /// Two stalls: the VM is booted at most twice, and the error carries
    /// both attempts.
    #[test]
    #[serial_test::parallel(env)]
    #[cfg(unix)]
    fn lima_start_reports_a_second_firmware_stall() {
        let limactl = ScriptedLimactl::new(2, true);
        let error = limactl
            .orch
            .start_vm(&"ah-stall".to_string())
            .expect_err("a second stall is an error");
        let message = error.to_string();
        assert!(message.contains("this was the second boot"), "{message}");
        assert_eq!(
            message
                .matches(r#"did not receive an event with the \"running\" status"#)
                .count(),
            2,
            "{message}"
        );
        assert!(message.contains("serialv.log ---\n(empty)"), "{message}");
        assert_eq!(
            limactl.lifecycle_calls(),
            [
                "start --tty=false ah-stall",
                "stop --force ah-stall",
                "start --tty=false ah-stall"
            ]
        );
    }

    /// A guest that wrote its console booted: its timeout is not the
    /// firmware stall, and it is reported without a second boot.
    #[test]
    #[serial_test::parallel(env)]
    #[cfg(unix)]
    fn lima_start_does_not_reboot_a_guest_that_booted() {
        let limactl = ScriptedLimactl::new(1, false);
        let error = limactl
            .orch
            .start_vm(&"ah-stall".to_string())
            .expect_err("the timeout is reported");
        assert!(
            error.to_string().contains("Ubuntu 25.10 lima-x hvc0"),
            "the console tail is reported: {error}"
        );
        assert_eq!(limactl.lifecycle_calls(), ["start --tty=false ah-stall"]);
    }
}
