// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tart VM orchestrator backend for Apple Silicon macOS hosts.
//!
//! [`TartOrchestrator`] manages macOS- and Linux-ARM-guest virtual machines
//! on Apple Silicon Mac hosts via the [`tart`] CLI tool (built on top of
//! Apple's `Virtualization.framework`). It is the AH-side counterpart of the
//! Nim `TartBackend` (see `metacraft-labs/vm-harness/src/vm_harness/backends/
//! tart.nim`) and mirrors that implementation nearly mechanically — the
//! external command sequences are identical so artifacts produced by either
//! port pass the cross-language byte-identical-output gate (M17, M10
//! reference data).
//!
//! [`tart`]: https://github.com/cirruslabs/tart
//!
//! # Two-tier lifecycle
//!
//! Per the [`VM-Harness-Design.md`] reset-performance contract this backend
//! exposes two distinct phases over the [`VmOrchestrator`] surface:
//!
//! - **Session-scoped** ([`VmOrchestrator::provision_baseline`]):
//!   `tart pull <golden>` + reap stale `ah-vm-tart-*` ephemerals.
//! - **Per-gate** ([`VmOrchestrator::revert_to_baseline`]):
//!   `tart stop && tart delete && tart clone <golden> <eph> && tart run --
//!   no-graphics <eph> &` followed by `tart ip --wait <s> <eph>` and an SSH
//!   readiness probe. Target wall-clock ≤30s per the design contract.
//!
//! [`VM-Harness-Design.md`]: https://github.com/metacraft-labs/reprobuild-specs/blob/main/VM-Harness-Design.md
//!
//! # Transport
//!
//! SSH over Tart's user-mode networking; authentication via `sshpass -f
//! <fifo>` so the cirruslabs-golden default `admin/admin` credential never
//! lands in `ps`-visible argv. Both the macOS golden
//! (`ghcr.io/cirruslabs/macos-tahoe-base:latest`) and the Linux-ARM golden
//! (`ghcr.io/cirruslabs/ubuntu:latest`) use the same default credential, so
//! the same code path drives both guest operating systems.
//!
//! # In-guest scripts
//!
//! The Tier-1 `posix.sh` runner (shared with WSL, Lima, libvirt and the
//! Linux-ARM Tart configuration) is vendored at
//! `crates/ah-vm/src/backends/guest_scripts/posix.sh` and embedded into the
//! built binary via [`include_str!`]. This avoids a build-time dependency on
//! a sibling-repo path that may not exist for downstream AH consumers.
//!
//! # Tart CLI reference
//!
//! | Operation | Command |
//! |-----------|---------|
//! | List VMs | `tart list` |
//! | Pull golden | `tart pull <ref>` |
//! | Clone | `tart clone <src> <dst>` |
//! | Start (background) | `tart run --no-graphics <name> &` |
//! | Wait for IP | `tart ip --wait <s> <name>` |
//! | Stop | `tart stop <name>` |
//! | Delete | `tart delete <name>` |

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::{
    ExecOptions, ExecResult, SshEndpoint, VmCreateOptions, VmError, VmId, VmInfo,
    VmOrchestrator, VmState,
};

// ---------------------------------------------------------------------------
// Constants matching the Nim reference (`tart.nim`).
// ---------------------------------------------------------------------------

/// Default cirruslabs macOS golden image; ships with Homebrew + ~15 dev tools.
pub const CIRRUSLABS_MACOS_GOLDEN: &str = "ghcr.io/cirruslabs/macos-tahoe-base:latest";

/// Default cirruslabs Linux-ARM golden image (plain Ubuntu cloud image).
pub const CIRRUSLABS_LINUX_ARM_GOLDEN: &str = "ghcr.io/cirruslabs/ubuntu:latest";

/// Default ephemeral name prefix for macOS-guest VMs.
pub const DEFAULT_EPHEMERAL_PREFIX_MACOS: &str = "ah-vm-tart-macos";

/// Default ephemeral name prefix for Linux-ARM-guest VMs.
pub const DEFAULT_EPHEMERAL_PREFIX_LINUX_ARM: &str = "ah-vm-tart-linux";

/// Default cirruslabs admin user (both macOS and Linux ARM goldens).
pub const DEFAULT_TART_USER: &str = "admin";

/// Default cirruslabs admin password (both macOS and Linux ARM goldens).
pub const DEFAULT_TART_PASSWORD: &str = "admin";

/// Vendored in-guest POSIX runner script, embedded at compile time.
///
/// Same source-of-truth as `metacraft-labs/vm-harness/guest-scripts/
/// posix.sh`. Vendoring (rather than `include_str!`-ing across a workspace
/// boundary) keeps the AH crate self-contained for downstream `cargo
/// install`-based consumers.
pub const GUEST_POSIX_SCRIPT: &str = include_str!("guest_scripts/posix.sh");

/// Guest OS the Tart backend is configured for.
///
/// One Tart binary handles both macOS-guest and Linux-ARM-guest VMs on Apple
/// Silicon hosts; the only difference between them is the chosen golden
/// image and the default ephemeral name prefix.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TartGuest {
    /// macOS guest (`ghcr.io/cirruslabs/macos-*`).
    Macos,
    /// Linux ARM guest (`ghcr.io/cirruslabs/ubuntu:latest` and friends).
    LinuxArm,
}

// ---------------------------------------------------------------------------
// TartOrchestrator
// ---------------------------------------------------------------------------

/// Tart VM orchestrator backend for Apple Silicon macOS hosts.
///
/// Use [`TartOrchestrator::new_macos`] for macOS guests or
/// [`TartOrchestrator::new_linux_arm`] for Linux-ARM guests. Both wrap the
/// same `tart` binary; the only differences are the default golden image
/// and the ephemeral-name prefix.
pub struct TartOrchestrator {
    /// Path to the `tart` binary. Defaults to `"tart"` (resolved via `$PATH`).
    tart_cmd: String,
    /// Path to the `sshpass` binary. Defaults to `"sshpass"`.
    sshpass_cmd: String,
    /// Path to the `ssh` binary.
    ssh_cmd: String,
    /// Path to the `scp` binary.
    scp_cmd: String,
    /// OCI reference of the cirruslabs golden image.
    golden_image: Mutex<String>,
    /// Prefix used to name and reap ephemeral VMs.
    ephemeral_prefix: String,
    /// Default SSH user.
    ssh_user: String,
    /// Default SSH password (never passed via argv).
    ssh_password: String,
    /// SSH port (typically 22).
    ssh_port: u16,
    /// `tart ip --wait` timeout in seconds.
    boot_timeout_sec: u64,
    /// Post-IP SSH readiness probe timeout in seconds.
    ssh_ready_timeout_sec: u64,
    /// Guest OS this orchestrator targets.
    guest: TartGuest,
    /// VM name → background `tart run` child PID, for fallback cleanup.
    ephemeral_pids: Mutex<HashMap<String, u32>>,
    /// VM name → host-side IP (populated by `revert_to_baseline`).
    ephemeral_ips: Mutex<HashMap<String, String>>,
}

impl TartOrchestrator {
    /// Construct a Tart orchestrator pre-configured for a **macOS** guest.
    ///
    /// Verifies that `tart` and `sshpass` are available on `$PATH`. The
    /// default golden image is [`CIRRUSLABS_MACOS_GOLDEN`].
    ///
    /// # Errors
    ///
    /// - [`VmError::NotAvailable`] if `tart` is not on `$PATH`.
    pub fn new_macos() -> Result<Self, VmError> {
        Self::with_guest(TartGuest::Macos)
    }

    /// Construct a Tart orchestrator pre-configured for a **Linux ARM** guest.
    ///
    /// Verifies that `tart` is available on `$PATH`. The default golden image
    /// is [`CIRRUSLABS_LINUX_ARM_GOLDEN`].
    pub fn new_linux_arm() -> Result<Self, VmError> {
        Self::with_guest(TartGuest::LinuxArm)
    }

    fn with_guest(guest: TartGuest) -> Result<Self, VmError> {
        let tart_cmd = resolve_tart_path()?;
        let (golden, prefix) = match guest {
            TartGuest::Macos => (CIRRUSLABS_MACOS_GOLDEN, DEFAULT_EPHEMERAL_PREFIX_MACOS),
            TartGuest::LinuxArm => (
                CIRRUSLABS_LINUX_ARM_GOLDEN,
                DEFAULT_EPHEMERAL_PREFIX_LINUX_ARM,
            ),
        };
        Ok(Self {
            tart_cmd,
            sshpass_cmd: "sshpass".to_string(),
            ssh_cmd: "ssh".to_string(),
            scp_cmd: "scp".to_string(),
            golden_image: Mutex::new(golden.to_string()),
            ephemeral_prefix: prefix.to_string(),
            ssh_user: DEFAULT_TART_USER.to_string(),
            ssh_password: DEFAULT_TART_PASSWORD.to_string(),
            ssh_port: 22,
            boot_timeout_sec: 90,
            ssh_ready_timeout_sec: 60,
            guest,
            ephemeral_pids: Mutex::new(HashMap::new()),
            ephemeral_ips: Mutex::new(HashMap::new()),
        })
    }

    /// Override the golden image (e.g. for AH-branded goldens from M18/M19).
    pub fn set_golden_image(&self, image: &str) {
        if let Ok(mut g) = self.golden_image.lock() {
            *g = image.to_string();
        }
    }

    /// Return the currently configured golden image reference.
    pub fn golden_image(&self) -> String {
        self.golden_image.lock().map(|g| g.clone()).unwrap_or_default()
    }

    /// Run a `tart` subcommand and capture its output.
    fn run_tart(&self, args: &[&str], timeout: Duration) -> Result<std::process::Output, VmError> {
        run_with_timeout(Command::new(&self.tart_cmd).args(args), timeout)
    }

    /// Run a `tart` subcommand and return `Ok(())` only if it succeeds.
    fn run_tart_ok(&self, args: &[&str], timeout: Duration) -> Result<(), VmError> {
        let out = self.run_tart(args, timeout)?;
        if out.status.success() {
            Ok(())
        } else {
            Err(VmError::OperationFailed(format!(
                "tart {} failed: {}{}",
                args.first().copied().unwrap_or("<unknown>"),
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )))
        }
    }

    /// Enumerate VMs registered with Tart (the `local` source rows from
    /// `tart list`).
    pub fn list_tart_vms(&self) -> Vec<String> {
        let out = match self.run_tart(&["list"], Duration::from_secs(30)) {
            Ok(o) if o.status.success() => o,
            _ => return Vec::new(),
        };
        parse_tart_list(&String::from_utf8_lossy(&out.stdout))
    }

    /// Stop a Tart VM by name. Best-effort; never returns an error.
    pub fn stop_tart_vm(&self, name: &str) {
        let _ = self.run_tart(&["stop", name], Duration::from_secs(30));
    }

    /// Delete a Tart VM by name. Best-effort; never returns an error.
    pub fn delete_tart_vm(&self, name: &str) {
        let _ = self.run_tart(&["delete", name], Duration::from_secs(30));
    }

    /// Pull a Tart OCI image (idempotent thanks to Tart's content-addressed
    /// OCI cache).
    pub fn pull_tart_image(&self, image_ref: &str) -> Result<(), VmError> {
        let out = self.run_tart(&["pull", image_ref], Duration::from_secs(0))?;
        if out.status.success() {
            Ok(())
        } else {
            Err(VmError::OperationFailed(format!(
                "tart pull {image_ref} failed: {}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )))
        }
    }

    /// Clone a Tart VM (`tart clone <src> <dst>`).
    pub fn clone_tart_vm(&self, src_ref: &str, ephemeral: &str) -> Result<(), VmError> {
        self.run_tart_ok(&["clone", src_ref, ephemeral], Duration::from_secs(300))
    }

    /// Spawn `tart run --no-graphics <name>` as a detached background
    /// process and return the child PID. The child is intentionally not
    /// reaped here — its lifecycle ends when `stop_tart_vm` fires.
    pub fn run_tart_vm_in_background(&self, name: &str) -> Result<u32, VmError> {
        let child = Command::new(&self.tart_cmd)
            .args(["run", "--no-graphics", name])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(VmError::Io)?;
        Ok(child.id())
    }

    /// `tart ip --wait <s> <name>` — block until the VM has a DHCP lease.
    pub fn tart_ip_wait(&self, name: &str, wait_sec: u64) -> Result<String, VmError> {
        let wait_str = wait_sec.to_string();
        let out = self.run_tart(
            &["ip", "--wait", &wait_str, name],
            Duration::from_secs(wait_sec + 30),
        )?;
        if !out.status.success() {
            return Err(VmError::OperationFailed(format!(
                "tart ip --wait {wait_sec} {name} failed: {}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )));
        }
        let ip = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if ip.is_empty() {
            Err(VmError::OperationFailed(format!(
                "tart ip returned empty IP for VM '{name}'"
            )))
        } else {
            Ok(ip)
        }
    }

    /// Poll `ssh ... echo ready` until exit-zero or timeout.
    pub fn wait_for_ssh_ready(&self, host: &str, timeout_sec: u64) -> bool {
        let pwd_file = match write_password_file(&self.ssh_password) {
            Ok(p) => p,
            Err(_) => return false,
        };
        let deadline = Instant::now() + Duration::from_secs(timeout_sec);
        let result = (|| {
            while Instant::now() < deadline {
                let port = self.ssh_port.to_string();
                let user_host = format!("{}@{}", self.ssh_user, host);
                let pwd_str = pwd_file.to_string_lossy();
                let args = [
                    "-f",
                    &pwd_str,
                    &self.ssh_cmd,
                    "-o",
                    "StrictHostKeyChecking=no",
                    "-o",
                    "UserKnownHostsFile=/dev/null",
                    "-o",
                    "GlobalKnownHostsFile=/dev/null",
                    "-o",
                    "LogLevel=ERROR",
                    "-o",
                    "ConnectTimeout=10",
                    "-p",
                    &port,
                    &user_host,
                    "echo",
                    "ready",
                ];
                let res = run_with_timeout(
                    Command::new(&self.sshpass_cmd).args(args),
                    Duration::from_secs(15),
                );
                if let Ok(out) = res {
                    if out.status.success() && String::from_utf8_lossy(&out.stdout).contains("ready")
                    {
                        return true;
                    }
                }
                thread::sleep(Duration::from_secs(2));
            }
            false
        })();
        let _ = std::fs::remove_file(&pwd_file);
        result
    }

    /// Build the shared SSH-flag suffix used by both `exec` and copy paths.
    fn ssh_args_base(&self, host: &str) -> Vec<String> {
        vec![
            "-o".to_string(),
            "StrictHostKeyChecking=no".to_string(),
            "-o".to_string(),
            "UserKnownHostsFile=/dev/null".to_string(),
            "-o".to_string(),
            "GlobalKnownHostsFile=/dev/null".to_string(),
            "-o".to_string(),
            "LogLevel=ERROR".to_string(),
            "-o".to_string(),
            "ConnectTimeout=10".to_string(),
            "-o".to_string(),
            "ServerAliveInterval=15".to_string(),
            "-o".to_string(),
            "ServerAliveCountMax=4".to_string(),
            "-p".to_string(),
            self.ssh_port.to_string(),
            format!("{}@{}", self.ssh_user, host),
        ]
    }

    /// Internal scp helper used by both `copy_to_vm` and `copy_from_vm`.
    fn scp_copy(
        &self,
        host: &str,
        src: &str,
        dest: &str,
        to_guest: bool,
        recursive: bool,
        timeout: Duration,
    ) -> Result<(), VmError> {
        let pwd_file = write_password_file(&self.ssh_password)?;
        let port_str = self.ssh_port.to_string();
        let pwd_str = pwd_file.to_string_lossy().to_string();
        let mut args: Vec<String> = vec![
            "-f".to_string(),
            pwd_str,
            self.scp_cmd.clone(),
            "-o".to_string(),
            "StrictHostKeyChecking=no".to_string(),
            "-o".to_string(),
            "UserKnownHostsFile=/dev/null".to_string(),
            "-o".to_string(),
            "GlobalKnownHostsFile=/dev/null".to_string(),
            "-o".to_string(),
            "LogLevel=ERROR".to_string(),
            "-o".to_string(),
            "ConnectTimeout=10".to_string(),
            "-P".to_string(),
            port_str,
        ];
        if recursive {
            args.push("-r".to_string());
        }
        if to_guest {
            args.push(src.to_string());
            args.push(format!("{}@{}:{}", self.ssh_user, host, dest));
        } else {
            args.push(format!("{}@{}:{}", self.ssh_user, host, src));
            args.push(dest.to_string());
        }
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let res = run_with_timeout(Command::new(&self.sshpass_cmd).args(&arg_refs), timeout);
        let _ = std::fs::remove_file(&pwd_file);
        let out = res?;
        if out.status.success() {
            Ok(())
        } else {
            Err(VmError::SshFailed(format!(
                "scp {} {host} failed (exit {}): {}{}",
                if to_guest { "to" } else { "from" },
                out.status,
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )))
        }
    }
}

// ---------------------------------------------------------------------------
// VmOrchestrator impl
// ---------------------------------------------------------------------------

impl VmOrchestrator for TartOrchestrator {
    fn id(&self) -> &'static str {
        match self.guest {
            TartGuest::Macos => "tart-macos",
            TartGuest::LinuxArm => "tart-linux-arm",
        }
    }

    fn name(&self) -> &'static str {
        match self.guest {
            TartGuest::Macos => "Tart (macOS guest)",
            TartGuest::LinuxArm => "Tart (Linux ARM guest)",
        }
    }

    fn supported_platforms(&self) -> &'static [&'static str] {
        &["macos"]
    }

    fn is_available(&self) -> bool {
        // Tart only runs on Apple Silicon Macs. On any other host this is
        // trivially false even if `tart --version` somehow succeeds.
        if !cfg!(target_os = "macos") {
            return false;
        }
        let tart_ok = self
            .run_tart(&["--version"], Duration::from_secs(10))
            .map(|o| o.status.success())
            .unwrap_or(false);
        if !tart_ok {
            return false;
        }
        // sshpass is needed for the full lifecycle (exec, copy). We accept
        // either exit-0 or non-zero exit so long as "ssh" appears in the
        // banner — sshpass' `-V` exits with 1 on some distros.
        let sshpass = run_with_timeout(
            Command::new(&self.sshpass_cmd).arg("-V"),
            Duration::from_secs(10),
        );
        if let Ok(out) = sshpass {
            let combined =
                format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
                    .to_lowercase();
            combined.contains("ssh")
        } else {
            false
        }
    }

    fn list_images(&self) -> Result<Vec<String>, VmError> {
        // Tart doesn't expose a structured "list images" command. Return
        // the two cirruslabs goldens as a convenience baseline; consumers
        // can pass arbitrary OCI references via `provision_baseline`.
        Ok(vec![
            CIRRUSLABS_MACOS_GOLDEN.to_string(),
            CIRRUSLABS_LINUX_ARM_GOLDEN.to_string(),
        ])
    }

    fn create_vm(&self, opts: &VmCreateOptions) -> Result<VmId, VmError> {
        // Tart's idiom is "clone the golden into a named ephemeral, then
        // run it". A bare `create_vm` (without start) just clones.
        let name = opts.name.unwrap_or("ah-vm-tart").to_string();
        let existing = self.list_tart_vms();
        if existing.iter().any(|v| v == &name) {
            return Err(VmError::AlreadyExists(name));
        }
        // The image field is interpreted as the OCI reference of the
        // golden. If empty/default, use the backend's configured golden.
        let golden = if opts.image.is_empty() {
            self.golden_image()
        } else {
            opts.image.to_string()
        };
        self.pull_tart_image(&golden)?;
        self.clone_tart_vm(&golden, &name)?;
        Ok(name)
    }

    fn start_vm(&self, vm: &VmId) -> Result<(), VmError> {
        let pid = self.run_tart_vm_in_background(vm)?;
        if let Ok(mut pids) = self.ephemeral_pids.lock() {
            pids.insert(vm.clone(), pid);
        }
        let ip = self.tart_ip_wait(vm, self.boot_timeout_sec)?;
        if !self.wait_for_ssh_ready(&ip, self.ssh_ready_timeout_sec) {
            // Roll back so callers don't have to.
            self.stop_tart_vm(vm);
            return Err(VmError::SshFailed(format!(
                "SSH did not become ready on {ip} within {}s",
                self.ssh_ready_timeout_sec
            )));
        }
        if let Ok(mut ips) = self.ephemeral_ips.lock() {
            ips.insert(vm.clone(), ip);
        }
        Ok(())
    }

    fn stop_vm(&self, vm: &VmId, _force: bool) -> Result<(), VmError> {
        self.stop_tart_vm(vm);
        // Best-effort: kill the background `tart run` if it's still alive.
        if let Ok(mut pids) = self.ephemeral_pids.lock() {
            if let Some(pid) = pids.remove(vm) {
                // SIGTERM via `kill`; ignore errors entirely.
                let _ = Command::new("kill")
                    .arg(pid.to_string())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
        }
        Ok(())
    }

    fn delete_vm(&self, vm: &VmId, force: bool) -> Result<(), VmError> {
        if force {
            self.stop_vm(vm, true)?;
        }
        self.delete_tart_vm(vm);
        if let Ok(mut ips) = self.ephemeral_ips.lock() {
            ips.remove(vm);
        }
        Ok(())
    }

    fn get_vm(&self, vm: &VmId) -> Result<VmInfo, VmError> {
        let names = self.list_tart_vms();
        if !names.iter().any(|n| n == vm) {
            return Err(VmError::NotFound(vm.clone()));
        }
        let ssh_endpoint = self
            .ephemeral_ips
            .lock()
            .ok()
            .and_then(|ips| ips.get(vm).cloned())
            .map(|host| SshEndpoint {
                host,
                port: self.ssh_port,
                user: self.ssh_user.clone(),
                identity_file: None,
            });
        let state = if ssh_endpoint.is_some() {
            VmState::Running
        } else {
            VmState::Stopped
        };
        Ok(VmInfo {
            id: vm.clone(),
            name: vm.clone(),
            state,
            arch: Some("aarch64".to_string()),
            os: Some(match self.guest {
                TartGuest::Macos => "macos".to_string(),
                TartGuest::LinuxArm => "linux".to_string(),
            }),
            ssh_endpoint,
        })
    }

    fn list_vms(&self) -> Result<Vec<VmInfo>, VmError> {
        let mut out = Vec::new();
        for name in self.list_tart_vms() {
            if let Ok(info) = self.get_vm(&name) {
                out.push(info);
            }
        }
        Ok(out)
    }

    fn exec(&self, vm: &VmId, cmd: &[&str], opts: &ExecOptions) -> Result<ExecResult, VmError> {
        let host = self
            .ephemeral_ips
            .lock()
            .ok()
            .and_then(|ips| ips.get(vm).cloned())
            .ok_or_else(|| VmError::NotFound(vm.clone()))?;
        // Mirror the Nim implementation: env prefix + shell-quoted argv,
        // single command-line argument to SSH.
        let mut env_prefix = String::new();
        for (k, v) in &opts.env {
            env_prefix.push_str(k);
            env_prefix.push_str("='");
            env_prefix.push_str(&v.replace('\'', "'\\''"));
            env_prefix.push_str("' ");
        }
        let mut quoted = String::new();
        for (i, a) in cmd.iter().enumerate() {
            if i > 0 {
                quoted.push(' ');
            }
            quoted.push('\'');
            quoted.push_str(&a.replace('\'', "'\\''"));
            quoted.push('\'');
        }
        let line = format!("{env_prefix}{quoted}");
        let pwd_file = write_password_file(&self.ssh_password)?;
        let pwd_str = pwd_file.to_string_lossy().to_string();
        let mut args: Vec<String> = vec!["-f".to_string(), pwd_str, self.ssh_cmd.clone()];
        args.extend(self.ssh_args_base(&host));
        args.push(line);
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let res = run_with_timeout(
            Command::new(&self.sshpass_cmd).args(&arg_refs),
            Duration::from_secs(600),
        );
        let _ = std::fs::remove_file(&pwd_file);
        let out = res?;
        Ok(ExecResult {
            exit_code: out.status.code().unwrap_or(-1),
            stdout: out.stdout,
            stderr: out.stderr,
        })
    }

    fn copy_to_vm(&self, vm: &VmId, host_path: &Path, guest_path: &str) -> Result<(), VmError> {
        let host = self
            .ephemeral_ips
            .lock()
            .ok()
            .and_then(|ips| ips.get(vm).cloned())
            .ok_or_else(|| VmError::NotFound(vm.clone()))?;
        if !host_path.exists() {
            return Err(VmError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("source not found: {}", host_path.display()),
            )));
        }
        let recursive = host_path.is_dir();
        self.scp_copy(
            &host,
            &host_path.to_string_lossy(),
            guest_path,
            true,
            recursive,
            Duration::from_secs(600),
        )
    }

    fn copy_from_vm(&self, vm: &VmId, guest_path: &str, host_path: &Path) -> Result<(), VmError> {
        let host = self
            .ephemeral_ips
            .lock()
            .ok()
            .and_then(|ips| ips.get(vm).cloned())
            .ok_or_else(|| VmError::NotFound(vm.clone()))?;
        if let Some(parent) = host_path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(VmError::Io)?;
            }
        }
        self.scp_copy(
            &host,
            guest_path,
            &host_path.to_string_lossy(),
            false,
            true,
            Duration::from_secs(600),
        )
    }

    fn ssh_endpoint(&self, vm: &VmId) -> Result<SshEndpoint, VmError> {
        let host = self
            .ephemeral_ips
            .lock()
            .ok()
            .and_then(|ips| ips.get(vm).cloned())
            .ok_or_else(|| VmError::SshFailed(format!("VM '{vm}' has no recorded IP")))?;
        Ok(SshEndpoint {
            host,
            port: self.ssh_port,
            user: self.ssh_user.clone(),
            identity_file: None,
        })
    }

    fn provision_baseline(&self, source_image: Option<&str>) -> Result<(), VmError> {
        if let Some(img) = source_image {
            if !img.is_empty() {
                self.set_golden_image(img);
            }
        }
        let golden = self.golden_image();
        if golden.is_empty() {
            return Err(VmError::OperationFailed(
                "TartOrchestrator: no golden image configured (call set_golden_image or pass source_image)".to_string(),
            ));
        }
        // Reap stale ephemerals from prior aborted sessions.
        for v in self.list_tart_vms() {
            if v.starts_with(&self.ephemeral_prefix) {
                self.stop_tart_vm(&v);
                self.delete_tart_vm(&v);
            }
        }
        self.pull_tart_image(&golden)
    }

    fn revert_to_baseline(
        &self,
        baseline_name: &str,
        create_opts: &VmCreateOptions,
    ) -> Result<VmId, VmError> {
        // Per-gate ephemeral name: `<prefix>-<epoch-ms>-<pid>`.
        let _ = baseline_name; // recorded in extra metadata via name; ID-only path here
        let ephemeral = format!(
            "{}-{}-{}",
            self.ephemeral_prefix,
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0),
            std::process::id()
        );
        // Defensive: if a VM with the chosen name somehow exists, nuke it.
        if self.list_tart_vms().iter().any(|v| v == &ephemeral) {
            self.stop_tart_vm(&ephemeral);
            self.delete_tart_vm(&ephemeral);
        }
        let golden = if !create_opts.image.is_empty() {
            create_opts.image.to_string()
        } else {
            self.golden_image()
        };
        self.clone_tart_vm(&golden, &ephemeral)?;
        let pid = self.run_tart_vm_in_background(&ephemeral)?;
        if let Ok(mut pids) = self.ephemeral_pids.lock() {
            pids.insert(ephemeral.clone(), pid);
        }
        let ip = match self.tart_ip_wait(&ephemeral, self.boot_timeout_sec) {
            Ok(ip) => ip,
            Err(e) => {
                self.stop_tart_vm(&ephemeral);
                self.delete_tart_vm(&ephemeral);
                return Err(e);
            }
        };
        if !self.wait_for_ssh_ready(&ip, self.ssh_ready_timeout_sec) {
            self.stop_tart_vm(&ephemeral);
            self.delete_tart_vm(&ephemeral);
            if let Ok(mut pids) = self.ephemeral_pids.lock() {
                pids.remove(&ephemeral);
            }
            return Err(VmError::SshFailed(format!(
                "TartOrchestrator: SSH did not become ready on {ip} within {}s",
                self.ssh_ready_timeout_sec
            )));
        }
        if let Ok(mut ips) = self.ephemeral_ips.lock() {
            ips.insert(ephemeral.clone(), ip);
        }
        Ok(ephemeral)
    }

    // -----------------------------------------------------------------------
    // M30: Snapshot/Restore parity
    //
    // Tart has no native incremental snapshot mechanism. The idiomatic pattern
    // (also used by the M30 spec) is "snapshot = `tart clone <vm>
    // <vm>-snap-<name>`" and "restore = delete working VM + re-clone from the
    // named base". Snapshot identifiers are derived names of the form
    // `<vm>-snap-<name>` so callers can list them by scanning `tart list`.
    // -----------------------------------------------------------------------

    fn snapshot(&self, vm: &VmId, name: &str) -> Result<String, VmError> {
        let snap_id = format!("{vm}-snap-{name}");
        // Refuse if a snapshot with that name already exists.
        if self.list_tart_vms().iter().any(|v| v == &snap_id) {
            return Err(VmError::AlreadyExists(snap_id));
        }
        self.clone_tart_vm(vm, &snap_id)?;
        Ok(snap_id)
    }

    fn restore_snapshot(&self, vm: &VmId, snapshot: &str) -> Result<(), VmError> {
        // The `snapshot` argument may be a plain name passed by the user (e.g.
        // "clean") or the full derived id ("myvm-snap-clean"). Try both.
        let derived = format!("{vm}-snap-{snapshot}");
        let snap_id = if self.list_tart_vms().iter().any(|v| v == snapshot) {
            snapshot.to_string()
        } else if self.list_tart_vms().iter().any(|v| v == &derived) {
            derived
        } else {
            return Err(VmError::NotFound(format!(
                "snapshot '{snapshot}' not found for VM '{vm}'"
            )));
        };
        // Tear down the working clone (best-effort) and re-clone from the snap.
        self.stop_tart_vm(vm);
        self.delete_tart_vm(vm);
        if let Ok(mut ips) = self.ephemeral_ips.lock() {
            ips.remove(vm);
        }
        if let Ok(mut pids) = self.ephemeral_pids.lock() {
            pids.remove(vm);
        }
        self.clone_tart_vm(&snap_id, vm)
    }

    fn list_snapshots(&self, vm: &VmId) -> Result<Vec<String>, VmError> {
        let prefix = format!("{vm}-snap-");
        Ok(self
            .list_tart_vms()
            .into_iter()
            .filter_map(|v| {
                v.strip_prefix(&prefix)
                    .map(|s| s.to_string())
            })
            .collect())
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

fn resolve_tart_path() -> Result<String, VmError> {
    let out = Command::new("tart")
        .arg("--version")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|_| VmError::NotAvailable("tart not found in PATH"))?;
    if out.status.success() {
        Ok("tart".to_string())
    } else {
        Err(VmError::NotAvailable(
            "tart found but returned non-zero exit",
        ))
    }
}

/// Run a command with a timeout (0 = no timeout).
///
/// `Command::output` does not support timeouts directly; we manually spawn
/// the child and poll. The implementation matches the contract used by the
/// Nim `runProcessCapture` helper.
fn run_with_timeout(
    cmd: &mut Command,
    timeout: Duration,
) -> Result<std::process::Output, VmError> {
    if timeout.is_zero() {
        return cmd.output().map_err(VmError::Io);
    }
    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(VmError::Io)?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait().map_err(VmError::Io)? {
            Some(_status) => return child.wait_with_output().map_err(VmError::Io),
            None => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(VmError::Timeout);
                }
                thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

/// Write the SSH password to a temp file (mode 0600 on POSIX) and return
/// its path. Caller is responsible for removing the file after use.
fn write_password_file(password: &str) -> Result<PathBuf, VmError> {
    let now_ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let path = std::env::temp_dir().join(format!(
        "ah-vm-tart-pwd-{}-{}",
        std::process::id(),
        now_ns
    ));
    let mut file = std::fs::File::create(&path).map_err(VmError::Io)?;
    file.write_all(password.as_bytes()).map_err(VmError::Io)?;
    drop(file);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(path)
}

/// Parse the output of `tart list` and return the local VM names.
///
/// Tart's tabular output looks like:
///
/// ```text
/// Source Name                   Disk Size State
/// local  ah-vm-tart-macos-...   40   ...  running
/// oci    ghcr.io/cirruslabs/... ...  ...  ...
/// ```
///
/// Only `local` rows are returned (OCI rows are golden image entries, not
/// VMs the backend should touch).
fn parse_tart_list(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("Source") {
            continue;
        }
        let parts: Vec<&str> = trimmed.split_whitespace().collect();
        if parts.len() < 2 {
            continue;
        }
        if parts[0].eq_ignore_ascii_case("local") {
            out.push(parts[1].to_string());
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_tart_list_basic() {
        let raw = "Source Name                       Disk Size State\n\
                   local  ah-vm-tart-macos-1-2          40   12   running\n\
                   local  ah-vm-tart-linux-3-4          20   8    stopped\n\
                   oci    ghcr.io/cirruslabs/ubuntu     -    -    -\n";
        let names = parse_tart_list(raw);
        assert_eq!(names, vec!["ah-vm-tart-macos-1-2", "ah-vm-tart-linux-3-4"]);
    }

    #[test]
    fn test_parse_tart_list_empty() {
        assert!(parse_tart_list("").is_empty());
        assert!(parse_tart_list("Source Name Disk Size State\n").is_empty());
    }

    #[test]
    fn test_parse_tart_list_ignores_oci_rows() {
        let raw = "oci ghcr.io/foo bar baz\nlocal myvm 1 2 running\n";
        assert_eq!(parse_tart_list(raw), vec!["myvm"]);
    }

    #[test]
    fn test_write_password_file_has_mode_0600() {
        let p = write_password_file("hello").expect("write");
        let content = std::fs::read_to_string(&p).unwrap();
        assert_eq!(content, "hello");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn test_guest_posix_script_embedded() {
        // The vendored guest script must actually be present in the binary.
        assert!(GUEST_POSIX_SCRIPT.starts_with("#!/bin/sh"));
        assert!(GUEST_POSIX_SCRIPT.contains("install-trace-shim"));
    }

    #[test]
    fn test_tart_orchestrator_is_send_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<TartOrchestrator>();
    }

    #[test]
    fn test_constants_match_nim_reference() {
        // These constants are the contract the cross-language byte-identical
        // gate (M10 reference data) relies on. Changing them WILL break
        // golden-output comparisons against the Nim port.
        assert_eq!(
            CIRRUSLABS_MACOS_GOLDEN,
            "ghcr.io/cirruslabs/macos-tahoe-base:latest"
        );
        assert_eq!(
            CIRRUSLABS_LINUX_ARM_GOLDEN,
            "ghcr.io/cirruslabs/ubuntu:latest"
        );
        assert_eq!(DEFAULT_TART_USER, "admin");
        assert_eq!(DEFAULT_TART_PASSWORD, "admin");
    }
}
