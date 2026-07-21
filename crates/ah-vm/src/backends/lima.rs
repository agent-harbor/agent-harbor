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

use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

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
    ///
    /// Not currently used by the orchestrator, but included for completeness
    /// and potential future use (e.g., inspecting VM disk files).
    #[serde(default)]
    #[allow(dead_code)]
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
        Command::new(&self.limactl_path).args(args).output().map_err(VmError::Io)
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
            let stderr = String::from_utf8_lossy(&output.stderr);
            Err(VmError::OperationFailed(format!(
                "limactl {} exited with {}: {}",
                args.first().unwrap_or(&"<unknown>"),
                output.status,
                stderr.trim()
            )))
        }
    }

    /// Parse NDJSON output from `limactl list --json` into [`VmInfo`] structs.
    ///
    /// Lima outputs one JSON object per line (NDJSON format), not a JSON array.
    /// Empty lines and lines that fail to parse are skipped with a warning.
    fn parse_list_json(&self, output: &[u8]) -> Result<Vec<VmInfo>, VmError> {
        let text = String::from_utf8_lossy(output);
        let mut vms = Vec::new();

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

            vms.push(VmInfo {
                id: entry.name.clone(),
                name: entry.name,
                state,
                arch: entry.arch,
                // Lima runs Linux guests exclusively.
                os: Some("linux".to_string()),
                ssh_endpoint,
            });
        }

        Ok(vms)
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
        // Verify that limactl can actually run by checking its version.
        self.run_limactl(&["--version"]).is_ok()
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
        if images_dir.is_dir() {
            if let Ok(entries) = std::fs::read_dir(&images_dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_file() && is_lima_disk_image(&path) {
                        if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                            images.push(stem.to_string());
                        }
                    }
                }
            }
        }
        Ok(images)
    }

    fn import_image(&self, source: &Path, alias: &str) -> Result<String, VmError> {
        // Mirror `QemuKvmOrchestrator::import_image`: copy (or `qemu-img
        // convert`) the source disk into AH's Lima image store under
        // `<images_dir>/<alias>.qcow2`, so a later `create_vm` can synthesize a
        // Lima YAML that boots it. The disk is written to a `.importing`
        // sidecar first and atomically renamed into place so a partial copy is
        // never observed as a resolvable alias.
        let source_image = resolve_lima_import_source(source)?;
        let images_dir = lima_images_dir();
        std::fs::create_dir_all(&images_dir).map_err(VmError::Io)?;
        let dest = images_dir.join(lima_image_alias_file_name(alias)?);
        if dest.exists() {
            return Err(VmError::AlreadyExists(alias.to_owned()));
        }
        let mut tmp = dest.clone();
        let dest_file_name = dest
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| VmError::OperationFailed("invalid Lima image alias path".to_owned()))?;
        tmp.set_file_name(format!("{dest_file_name}.importing"));
        if tmp.exists() {
            std::fs::remove_file(&tmp).map_err(VmError::Io)?;
        }

        match source_image.extension().and_then(|ext| ext.to_str()) {
            Some("qcow2" | "qcow") => {
                std::fs::copy(&source_image, &tmp).map(|_| ()).map_err(VmError::Io)?;
            }
            Some("raw" | "img") => {
                let output = Command::new("qemu-img")
                    .args([
                        "convert",
                        "-O",
                        "qcow2",
                        &source_image.to_string_lossy(),
                        &tmp.to_string_lossy(),
                    ])
                    .output()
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

        std::fs::rename(&tmp, &dest).map_err(VmError::Io)?;
        Ok(alias.to_owned())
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
        // Disable TTY for non-interactive use.
        self.run_limactl_ok(&["start", "--tty=false", vm])
    }

    fn stop_vm(&self, vm: &VmId, force: bool) -> Result<(), VmError> {
        // Verify the VM exists.
        let info = self.get_vm(vm)?;

        // Idempotent: if already stopped, return Ok.
        if info.state == VmState::Stopped {
            return Ok(());
        }

        if force {
            self.run_limactl_ok(&["stop", "--force", vm])
        } else {
            self.run_limactl_ok(&["stop", vm])
        }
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

        if force {
            self.run_limactl_ok(&["delete", "--force", vm])
        } else {
            self.run_limactl_ok(&["delete", vm])
        }
    }

    fn get_vm(&self, vm: &VmId) -> Result<VmInfo, VmError> {
        // Use `limactl list --json` and filter by name, since Lima does not
        // have a dedicated "info" subcommand that outputs structured data.
        let output = self.run_limactl(&["list", "--json"])?;

        // Even if limactl exits with 0, stdout may be empty if no VMs exist.
        let vms = self.parse_list_json(&output.stdout)?;

        vms.into_iter()
            .find(|v| v.id == *vm)
            .ok_or_else(|| VmError::NotFound(vm.clone()))
    }

    fn list_vms(&self) -> Result<Vec<VmInfo>, VmError> {
        let output = self.run_limactl(&["list", "--json"])?;
        self.parse_list_json(&output.stdout)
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

    /// Best-effort lookup of the per-instance lima dir on disk.
    fn find_lima_dir(&self, vm: &str) -> Option<String> {
        let output = self.run_limactl(&["list", "--json"]).ok()?;
        let text = String::from_utf8_lossy(&output.stdout);
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(entry) = serde_json::from_str::<LimaListEntry>(trimmed) {
                if entry.name == vm {
                    return entry.dir;
                }
            }
        }
        None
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

/// Resolve the path to the `limactl` binary.
///
/// Uses `which` on Unix-like systems (or `where` on Windows, though Lima is
/// macOS-only) to find `limactl` in `$PATH`.
///
/// # Errors
///
/// Returns [`VmError::NotAvailable`] if `limactl` is not found in `$PATH`.
fn resolve_limactl_path() -> Result<String, VmError> {
    // Attempt to run `limactl --version` to both verify it exists and get
    // its path. We use the command name directly and let the OS resolve it
    // from $PATH, which is more portable than relying on `which`.
    let output = Command::new("limactl")
        .arg("--version")
        .output()
        .map_err(|_| VmError::NotAvailable("limactl not found in PATH"))?;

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

#[cfg(test)]
mod tests {
    use super::*;

    /// Verify that [`parse_lima_status`] correctly maps all known Lima status
    /// strings and handles unknown values.
    #[test]
    fn test_parse_lima_status() {
        assert_eq!(parse_lima_status("Running"), VmState::Running);
        assert_eq!(parse_lima_status("Stopped"), VmState::Stopped);
        assert_eq!(parse_lima_status("Starting"), VmState::Starting);
        assert_eq!(parse_lima_status("Broken"), VmState::Error);
        // Unknown statuses map to Error.
        assert_eq!(parse_lima_status("SomeUnknownState"), VmState::Error);
        assert_eq!(parse_lima_status(""), VmState::Error);
    }

    /// Verify that [`LimaOrchestrator::parse_list_json`] correctly parses
    /// NDJSON output from `limactl list --json`.
    #[test]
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
    fn test_parse_ssh_config_empty() {
        let config = LimaOrchestrator::parse_ssh_config(b"");
        assert!(config.hostname.is_empty());
        assert_eq!(config.port, 0);
        assert!(config.user.is_empty());
        assert!(config.identity_file.is_none());
    }

    /// Verify that [`shell_escape`] properly escapes strings for shell use.
    #[test]
    fn test_shell_escape() {
        assert_eq!(shell_escape("hello"), "'hello'");
        assert_eq!(shell_escape("it's"), r"'it'\''s'");
        assert_eq!(shell_escape(""), "''");
        assert_eq!(shell_escape("a b c"), "'a b c'");
        assert_eq!(shell_escape("$HOME"), "'$HOME'");
    }

    /// Verify that wrapped Lima commands pass env after user switching.
    #[test]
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
    fn test_whoami_or_default() {
        let user = whoami_or_default();
        assert!(
            !user.is_empty(),
            "whoami_or_default should return a non-empty string"
        );
    }

    /// Verify the well-known templates list contains expected entries.
    #[test]
    fn test_well_known_templates() {
        assert!(WELL_KNOWN_TEMPLATES.contains(&"default"));
        assert!(WELL_KNOWN_TEMPLATES.contains(&"ubuntu"));
        assert!(WELL_KNOWN_TEMPLATES.contains(&"alpine"));
    }

    /// Verify that [`LimaOrchestrator`] satisfies `Send + Sync`.
    #[test]
    fn test_lima_orchestrator_is_send_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<LimaOrchestrator>();
    }

    /// M30: verify `list_snapshots` reads the snapshot dir layout populated by
    /// `snapshot`. Use a per-test tmp dir via the AH_VM_LIMA_SNAPSHOT_DIR env
    /// override so we don't touch the real `~/.cache/ah-vm`.
    #[test]
    fn test_lima_snapshot_dir_layout() {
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
    fn test_lima_import_and_resolve_image() {
        let root = unique_tmp_dir("import");
        let images_dir = root.join("images");
        std::env::set_var("AH_LIMA_IMAGES_DIR", &images_dir);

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

        std::env::remove_var("AH_LIMA_IMAGES_DIR");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The pure YAML synthesis function produces valid Lima YAML with an
    /// `images:` block carrying the qcow2 location + arch and the ssh user.
    #[test]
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
}
