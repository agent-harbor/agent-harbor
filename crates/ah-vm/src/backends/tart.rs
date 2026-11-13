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

use ah_process_output::{ReliableOutput, ReliableWaitWithOutput};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ah_cloud_bootstrap::{BootstrapPayload, stage_tart_bootstrap, tart_mount_argv};

use crate::{
    ExecOptions, ExecResult, SshEndpoint, VmCreateOptions, VmError, VmId, VmInfo, VmMountMode,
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
    /// Parent directory for per-VM bootstrap virtio-fs shares. Defaults
    /// to the system temp dir; tests override it so the staged share
    /// can be inspected without touching the host's real tmp.
    bootstrap_stage_parent: Mutex<PathBuf>,
    /// VM name → staged share dir, kept so `delete_vm` can clean up.
    bootstrap_share_dirs: Mutex<HashMap<String, PathBuf>>,
    /// VM name → tart argv fragment that the boot path will append to
    /// `tart run`. Surfaced for tests so they can assert on the wire
    /// command without booting a VM.
    bootstrap_argv: Mutex<HashMap<String, String>>,
    /// VM name → user-declared `--dir <tag>:<host_path>:<mode>` fragments
    /// captured at `create_vm` time and attached to `tart run` in
    /// `run_tart_vm_in_background`. Populated from `VmCreateOptions.mounts`
    /// so SC4 `[[stage.share]]` works on Tart. See
    /// `specs/Project-VM-Recipes.md §"Interaction with backends"`.
    user_mount_argv: Mutex<HashMap<String, Vec<String>>>,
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
            bootstrap_stage_parent: Mutex::new(std::env::temp_dir()),
            bootstrap_share_dirs: Mutex::new(HashMap::new()),
            bootstrap_argv: Mutex::new(HashMap::new()),
            user_mount_argv: Mutex::new(HashMap::new()),
        })
    }

    /// Override the parent directory under which per-VM bootstrap
    /// virtio-fs shares are staged. Used by tests so they can assert
    /// on a known location; defaults to the system temp dir.
    pub fn set_bootstrap_stage_parent(&self, parent: PathBuf) {
        if let Ok(mut p) = self.bootstrap_stage_parent.lock() {
            *p = parent;
        }
    }

    /// Test-only constructor that bypasses the `tart` PATH check. Used
    /// by the BI1 unit tests for the bootstrap-share staging path,
    /// which does not actually need the `tart` binary present.
    #[doc(hidden)]
    pub fn for_test_no_tart_binary() -> Self {
        Self {
            tart_cmd: "tart".to_string(),
            sshpass_cmd: "sshpass".to_string(),
            ssh_cmd: "ssh".to_string(),
            scp_cmd: "scp".to_string(),
            golden_image: Mutex::new(CIRRUSLABS_MACOS_GOLDEN.to_string()),
            ephemeral_prefix: DEFAULT_EPHEMERAL_PREFIX_MACOS.to_string(),
            ssh_user: DEFAULT_TART_USER.to_string(),
            ssh_password: DEFAULT_TART_PASSWORD.to_string(),
            ssh_port: 22,
            boot_timeout_sec: 90,
            ssh_ready_timeout_sec: 60,
            guest: TartGuest::Macos,
            ephemeral_pids: Mutex::new(HashMap::new()),
            ephemeral_ips: Mutex::new(HashMap::new()),
            bootstrap_stage_parent: Mutex::new(std::env::temp_dir()),
            bootstrap_share_dirs: Mutex::new(HashMap::new()),
            bootstrap_argv: Mutex::new(HashMap::new()),
            user_mount_argv: Mutex::new(HashMap::new()),
        }
    }

    /// Return the `--mount type=virtio-fs,...,ro=true` argv fragment
    /// the boot path will pass to `tart run` for the named VM, or
    /// `None` if no bootstrap share was staged. Surfaced for tests
    /// and diagnostic tooling; the production boot path appends the
    /// argv directly.
    pub fn bootstrap_argv_for(&self, vm: &str) -> Option<String> {
        self.bootstrap_argv.lock().ok().and_then(|m| m.get(vm).cloned())
    }

    /// Return the host-side staged share directory for `vm`, or `None`.
    pub fn bootstrap_share_dir_for(&self, vm: &str) -> Option<PathBuf> {
        self.bootstrap_share_dirs.lock().ok().and_then(|m| m.get(vm).cloned())
    }

    /// Create a VM and stage a bootstrap virtio-fs share alongside it.
    ///
    /// This is BI1's Tart wiring (see
    /// `milestones/Cloud-VM-Bootstrap-Wire.plan.org §BI1`). It:
    ///
    /// 1. Calls the standard `create_vm` flow (pull golden + clone).
    /// 2. Renders `payload` into a fresh per-VM tempdir using
    ///    [`ah_cloud_bootstrap::stage_tart_bootstrap`].
    /// 3. Records the resulting `--mount` argv so the eventual
    ///    `tart run` invocation passes the share read-only into the
    ///    guest.
    ///
    /// The argv string can be read back via [`Self::bootstrap_argv_for`]
    /// — useful in tests and for diagnostics. The host-side directory is
    /// cleaned up on [`Self::delete_vm`].
    pub fn create_vm_with_bootstrap(
        &self,
        opts: &VmCreateOptions,
        payload: &BootstrapPayload,
    ) -> Result<VmId, VmError> {
        let vm = self.create_vm(opts)?;
        self.stage_bootstrap_share(&vm, payload)?;
        Ok(vm)
    }

    /// Stage the BI1 bootstrap share for `vm` without invoking `tart`.
    ///
    /// This is the bootstrap-side half of [`Self::create_vm_with_bootstrap`]:
    /// it renders `payload` into a fresh per-VM tempdir and records the
    /// `--mount` argv. Tests use this directly so they can assert on
    /// the staged share without requiring `tart` on `$PATH`.
    pub fn stage_bootstrap_share(
        &self,
        vm: &VmId,
        payload: &BootstrapPayload,
    ) -> Result<(), VmError> {
        let parent = self
            .bootstrap_stage_parent
            .lock()
            .map(|p| p.clone())
            .map_err(|_| VmError::Other("bootstrap_stage_parent poisoned".into()))?;
        let dir = stage_tart_bootstrap(&parent, vm, payload)
            .map_err(|e| VmError::OperationFailed(format!("stage bootstrap share: {e}")))?;
        let argv = tart_mount_argv(&dir);
        if let Ok(mut m) = self.bootstrap_share_dirs.lock() {
            m.insert(vm.clone(), dir);
        }
        if let Ok(mut m) = self.bootstrap_argv.lock() {
            m.insert(vm.clone(), argv);
        }
        Ok(())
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

    fn try_list_tart_vms(&self) -> Result<Vec<String>, VmError> {
        let out = self.run_tart(&["list"], Duration::from_secs(30))?;
        if !out.status.success() {
            return Err(VmError::OperationFailed(format!(
                "tart list failed: {}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )));
        }
        Ok(parse_tart_list(&String::from_utf8_lossy(&out.stdout)))
    }

    /// Enumerate VMs registered with Tart (the `local` source rows from
    /// `tart list`). This legacy convenience remains best-effort; callers that
    /// make destructive decisions use the fallible image inventory instead.
    pub fn list_tart_vms(&self) -> Vec<String> {
        self.try_list_tart_vms().unwrap_or_default()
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
        let mut cmd = Command::new(&self.tart_cmd);
        cmd.args(["run", "--no-graphics"]);
        // If a BI1 bootstrap share was staged for this VM, attach it
        // so the in-VM `ah-bootstrap.service` (LR3) can read
        // `/Volumes/My Shared Files/ah-bootstrap/bootstrap.json` and
        // proceed with enrollment. Without this the BI1+BI2 chain
        // can't complete because the carrier never appears.
        if let Some(dir) = self.bootstrap_share_dir_for(name) {
            cmd.arg("--dir");
            // Tart's CLI uses `--dir tag:path:options` for shared
            // folders. The in-image LaunchDaemon expects the tag
            // `ah-bootstrap` and mount point `/Volumes/My Shared
            // Files/ah-bootstrap/`.
            cmd.arg(format!("ah-bootstrap:{}:ro", dir.display()));
        }
        // SC4 [[stage.share]] fragments captured during `create_vm` — one
        // `--dir tag:host:mode` flag per declared user mount. See
        // `specs/Project-VM-Recipes.md §"Interaction with backends"`.
        if let Ok(map) = self.user_mount_argv.lock() {
            if let Some(frags) = map.get(name) {
                for frag in frags {
                    cmd.arg("--dir");
                    cmd.arg(frag);
                }
            }
        }
        cmd.arg(name);
        let child = cmd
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
                    if out.status.success()
                        && String::from_utf8_lossy(&out.stdout).contains("ready")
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
            let combined = format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )
            .to_lowercase();
            combined.contains("ssh")
        } else {
            false
        }
    }

    fn list_images(&self) -> Result<Vec<String>, VmError> {
        // Tart represents local images as stopped/running VMs. Include
        // those local names so recipe retention can prune project images,
        // while preserving the two cirruslabs goldens as convenience
        // baselines for callers that expect them in the image list.
        let mut images = self.try_list_tart_vms()?;
        for golden in [CIRRUSLABS_MACOS_GOLDEN, CIRRUSLABS_LINUX_ARM_GOLDEN] {
            if !images.iter().any(|image| image == golden) {
                images.push(golden.to_string());
            }
        }
        Ok(images)
    }

    fn delete_image(&self, image: &str) -> Result<(), VmError> {
        self.run_tart_ok(&["delete", image], Duration::from_secs(300))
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
        // Treat the image as an alias if it's already in the local Tart
        // store — `tart pull` would error on a non-OCI alias, so we
        // probe the local list first and only pull on a miss. This lets
        // recipes name an Ah-built local image (e.g. `ah-test-runner-macos-v2`)
        // without requiring a remote pull.
        let golden = if opts.image.is_empty() {
            self.golden_image()
        } else {
            opts.image.to_string()
        };
        let local_hit = existing.iter().any(|v| v == &golden);
        if !local_hit {
            self.pull_tart_image(&golden)?;
        }
        self.clone_tart_vm(&golden, &name)?;

        // Capture user-declared shares (SC4 [[stage.share]]) so the
        // start path attaches them as `--dir tag:host:mode`. Tart's
        // virtio-fs share host path must exist; we surface a clear
        // error if it doesn't rather than letting `tart run` fail
        // opaquely.
        if !opts.mounts.is_empty() {
            let mut fragments: Vec<String> = Vec::with_capacity(opts.mounts.len());
            for m in &opts.mounts {
                let host_str = m.host_path.to_string_lossy().into_owned();
                if !m.host_path.exists() {
                    return Err(VmError::OperationFailed(format!(
                        "tart share '{}' host path not found: {}",
                        m.name, host_str
                    )));
                }
                let mode = match m.mode {
                    VmMountMode::ReadOnly => "ro",
                    VmMountMode::ReadWrite => "rw",
                };
                fragments.push(format!("{}:{}:{}", m.name, host_str, mode));
            }
            if let Ok(mut map) = self.user_mount_argv.lock() {
                map.insert(name.clone(), fragments);
            }
        }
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
        // Best-effort: tear down the bootstrap share dir if one was staged.
        if let Ok(mut shares) = self.bootstrap_share_dirs.lock() {
            if let Some(dir) = shares.remove(vm) {
                let _ = std::fs::remove_dir_all(&dir);
            }
        }
        if let Ok(mut argv) = self.bootstrap_argv.lock() {
            argv.remove(vm);
        }
        if let Ok(mut um) = self.user_mount_argv.lock() {
            um.remove(vm);
        }
        Ok(())
    }

    fn get_vm(&self, vm: &VmId) -> Result<VmInfo, VmError> {
        let names = self.list_tart_vms();
        if !names.iter().any(|n| n == vm) {
            return Err(VmError::NotFound(vm.clone()));
        }
        let ssh_endpoint =
            self.ephemeral_ips.lock().ok().and_then(|ips| ips.get(vm).cloned()).map(|host| {
                SshEndpoint {
                    host,
                    port: self.ssh_port,
                    user: self.ssh_user.clone(),
                    identity_file: None,
                }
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
            SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0),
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
            .filter_map(|v| v.strip_prefix(&prefix).map(|s| s.to_string()))
            .collect())
    }

    // -----------------------------------------------------------------------
    // SC4 Project VM Recipes extension hooks
    //
    // Implements `specs/Project-VM-Recipes.md §"Interaction with backends"`
    // for the Tart row of the backend table (Tart = FULL).
    // -----------------------------------------------------------------------

    fn finalize_as_image(&self, vm: &VmId, image_name: &str) -> Result<String, VmError> {
        // Per the spec table: "Tart: `tart stop` (clean) then the stopped VM
        // is itself the image". We `tart clone <vm> <image_name>` so the
        // working-VM name (with the build timestamp) remains queryable for
        // debugging, while a clean alias points at the finalized content.
        // If a previous image with `image_name` is in the way, replace it
        // (matches Tart's own `tart push --replace` semantics).
        let existing = self.list_tart_vms();
        if existing.iter().any(|v| v == image_name) {
            self.delete_tart_vm(image_name);
        }
        self.clone_tart_vm(vm, image_name)?;
        // The working VM is now redundant — drop it so the user's
        // `tart list` doesn't accumulate `*-build-<ts>` litter. Matches
        // the spec's "Finalize: Tart `tart stop` (clean) then the stopped
        // VM is itself the image" — we elevate `clone+delete` to give the
        // same end state while preserving the spec'd image name.
        self.delete_tart_vm(vm);
        if let Ok(mut ips) = self.ephemeral_ips.lock() {
            ips.remove(vm);
        }
        if let Ok(mut pids) = self.ephemeral_pids.lock() {
            pids.remove(vm);
        }
        if let Ok(mut um) = self.user_mount_argv.lock() {
            um.remove(vm);
        }
        Ok(image_name.to_string())
    }

    fn image_digest(&self, image: &str) -> Result<String, VmError> {
        // `tart` doesn't expose a public content-digest subcommand, but
        // the local VM bundle's config + disk are addressable on disk.
        // Until a richer API lands, surface the image's manifest path or
        // — failing that — fall back to the alias string itself. The
        // `RecipeDriver` (see `crates/ah-vm-recipe/src/driver.rs`) tolerates
        // `NotAvailable` here and uses the alias string as the cache-key
        // contributor, so we surface a NotAvailable for unknown aliases
        // and a stable string for known ones. This keeps the cache key
        // sensitive to "is this image present?" without misleadingly
        // claiming content-addressability.
        let present = self.try_list_tart_vms()?.iter().any(|v| v == image);
        if present {
            // Stable alias-derived label until `tart` exposes a content
            // digest subcommand. Marking it `tart-alias:<image>` (vs the
            // bare image name) keeps the cache-key composition explicit
            // about the trust level and is distinguishable from a real
            // content digest in build reports.
            Ok(format!("tart-alias:{image}"))
        } else {
            Err(VmError::NotFound(image.to_string()))
        }
    }

    /// SC22 C1a: `ah vm promote <image> --to <tag>`.
    ///
    /// Tart has no first-class "tag" primitive — aliasing happens by
    /// cloning the source bundle under the new name. If `tag` already
    /// exists we replace it (matches Tart's `tart push --replace` and
    /// our own `finalize_as_image` semantics).
    fn tag_image(&self, image: &str, tag: &str) -> Result<(), VmError> {
        let existing = self.list_tart_vms();
        if !existing.iter().any(|v| v == image) {
            return Err(VmError::NotFound(image.to_string()));
        }
        if image == tag {
            // No-op: promoting an image to its own name is harmless and
            // happens during recipe-driver dry runs.
            return Ok(());
        }
        if existing.iter().any(|v| v == tag) {
            self.delete_tart_vm(tag);
        }
        self.clone_tart_vm(image, tag)
    }

    /// SC22 C1d: `tart list --format json` carries each entry's
    /// `Size`, `State`, and (since Tart 2.x) a `Last Modified` field
    /// we can use as a coarse creation timestamp.
    ///
    /// We deliberately accept either `CreatedAt` (newer Tart builds)
    /// or `LastModified` (older builds that surface ctime only via
    /// the file mtime of the bundle's `config.json`); the surface here
    /// is the latest of whatever the row reports, which is what
    /// `--older-than` should compare against.
    fn image_created_at(&self, image: &str) -> Result<chrono::DateTime<chrono::Utc>, VmError> {
        let out = self.run_tart(&["list", "--format", "json"], Duration::from_secs(30))?;
        if !out.status.success() {
            return Err(VmError::OperationFailed(format!(
                "tart list --format json failed: {}",
                String::from_utf8_lossy(&out.stderr)
            )));
        }
        let payload = String::from_utf8_lossy(&out.stdout);
        parse_tart_image_created_at(&payload, image)
    }
}

/// SC22 C1d: extract the `CreatedAt` / `LastModified` field for
/// `image` from a `tart list --format json` payload. Factored out so
/// unit tests can pin the parsing contract without spawning `tart`.
fn parse_tart_image_created_at(
    payload: &str,
    image: &str,
) -> Result<chrono::DateTime<chrono::Utc>, VmError> {
    let value: serde_json::Value = serde_json::from_str(payload)
        .map_err(|e| VmError::OperationFailed(format!("parse tart list JSON: {e}")))?;
    let rows = value.as_array().ok_or_else(|| {
        VmError::OperationFailed("tart list JSON: expected top-level array".to_string())
    })?;
    for row in rows {
        let name = row.get("Name").and_then(|v| v.as_str());
        if name != Some(image) {
            continue;
        }
        // Try the candidate fields in priority order. Older Tart
        // releases only report `LastModified` (mtime of the bundle);
        // newer ones add `CreatedAt` (the wall-clock instant the
        // bundle was minted via `tart clone`). Either is good enough
        // for an age-based prune.
        for key in ["CreatedAt", "Created At", "LastModified", "Last Modified"] {
            if let Some(raw) = row.get(key).and_then(|v| v.as_str()) {
                if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(raw) {
                    return Ok(dt.with_timezone(&chrono::Utc));
                }
            }
        }
        return Err(VmError::OperationFailed(format!(
            "tart list row for '{image}' has no parseable CreatedAt / LastModified field"
        )));
    }
    Err(VmError::NotFound(image.to_string()))
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

fn resolve_tart_path() -> Result<String, VmError> {
    let mut probe = Command::new("tart");
    probe.arg("--version");
    let out = super::tool_version_probe(probe).map_err(|error| {
        if error.is_not_found() {
            VmError::NotAvailable("tart not found in PATH")
        } else {
            VmError::NotAvailable("tart --version did not answer")
        }
    })?;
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
fn run_with_timeout(cmd: &mut Command, timeout: Duration) -> Result<std::process::Output, VmError> {
    if timeout.is_zero() {
        return cmd.reliable_output().map_err(VmError::Io);
    }
    let mut child =
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(VmError::Io)?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait().map_err(VmError::Io)? {
            Some(_status) => return child.reliable_wait_with_output().map_err(VmError::Io),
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
    let now_ns = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let path =
        std::env::temp_dir().join(format!("ah-vm-tart-pwd-{}-{}", std::process::id(), now_ns));
    // The temp dir is world-writable and sticky, and the name is derived from
    // the pid and the clock, so it is guessable. Create the file with `0600`
    // already applied and with `create_new` (`O_CREAT | O_EXCL`), which never
    // follows a symlink: `File::create` would write the password through a
    // pre-planted link, and the old trailing `set_permissions` both left a
    // window at the process umask and discarded its own error.
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&path).map_err(VmError::Io)?;
    file.write_all(password.as_bytes()).map_err(VmError::Io)?;
    file.sync_all().map_err(VmError::Io)?;
    drop(file);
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
    #[serial_test::parallel(env)]
    fn test_parse_tart_list_basic() {
        let raw = "Source Name                       Disk Size State\n\
                   local  ah-vm-tart-macos-1-2          40   12   running\n\
                   local  ah-vm-tart-linux-3-4          20   8    stopped\n\
                   oci    ghcr.io/cirruslabs/ubuntu     -    -    -\n";
        let names = parse_tart_list(raw);
        assert_eq!(names, vec!["ah-vm-tart-macos-1-2", "ah-vm-tart-linux-3-4"]);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_tart_list_empty() {
        assert!(parse_tart_list("").is_empty());
        assert!(parse_tart_list("Source Name Disk Size State\n").is_empty());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_tart_list_ignores_oci_rows() {
        let raw = "oci ghcr.io/foo bar baz\nlocal myvm 1 2 running\n";
        assert_eq!(parse_tart_list(raw), vec!["myvm"]);
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn tart_image_inventory_and_probe_propagate_list_failure() {
        let temp = tempfile::tempdir().expect("create Tart inventory fixture");
        let tart = temp.path().join("tart");
        ah_test_process_tree::write_executable(
            &tart,
            "#!/bin/sh\nprintf 'synthetic tart list failure\\n' >&2\nexit 17\n",
        )
        .expect("write failing Tart fixture");
        let mut orch = TartOrchestrator::for_test_no_tart_binary();
        orch.tart_cmd = tart.to_string_lossy().into_owned();

        let inventory_error = orch
            .list_images()
            .expect_err("failed Tart inventory must not become an empty list");
        let probe_error = orch
            .image_exists("ah-project-image")
            .expect_err("failed Tart probe must not become authoritative absence");
        let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("target/test-logs/ah-vm-tart");
        std::fs::create_dir_all(&log_dir).expect("create Tart test log directory");
        let log_path = log_dir.join(format!(
            "tart-image-inventory-fails-closed-{}-{}.log",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("system clock before epoch")
                .as_nanos()
        ));
        let mut log = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&log_path)
            .expect("create unique Tart test log");
        writeln!(
            log,
            "inventory_error={inventory_error:#}\nprobe_error={probe_error:#}"
        )
        .expect("write Tart test log");
        let log_size = log.metadata().map(|metadata| metadata.len()).unwrap_or(0);

        assert!(
            matches!(inventory_error, VmError::OperationFailed(_))
                && matches!(probe_error, VmError::OperationFailed(_)),
            "Tart inventory uncertainty must remain an error; log={} ({log_size} bytes)",
            log_path.display()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn test_guest_posix_script_embedded() {
        // The vendored guest script must actually be present in the binary.
        assert!(GUEST_POSIX_SCRIPT.starts_with("#!/bin/sh"));
        assert!(GUEST_POSIX_SCRIPT.contains("install-trace-shim"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_tart_orchestrator_is_send_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<TartOrchestrator>();
    }

    /// SC22 C1d: `parse_tart_image_created_at` walks the JSON rows
    /// emitted by `tart list --format json` and returns the timestamp
    /// for the matching name. We accept both the modern `CreatedAt`
    /// field name and the older `LastModified` fallback.
    #[test]
    #[serial_test::parallel(env)]
    fn parse_tart_image_created_at_handles_created_at_field() {
        let payload = r#"[
          {"Source":"local","Name":"ah-old","Disk":40,"Size":12,"State":"stopped","CreatedAt":"2026-01-01T00:00:00Z"},
          {"Source":"local","Name":"ah-new","Disk":40,"Size":12,"State":"running","CreatedAt":"2026-06-10T12:00:00Z"}
        ]"#;
        let ts = parse_tart_image_created_at(payload, "ah-old").unwrap();
        assert_eq!(ts.to_rfc3339(), "2026-01-01T00:00:00+00:00");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn parse_tart_image_created_at_falls_back_to_last_modified() {
        let payload = r#"[
          {"Source":"local","Name":"ah-old","LastModified":"2025-12-31T23:59:00Z"}
        ]"#;
        let ts = parse_tart_image_created_at(payload, "ah-old").unwrap();
        assert_eq!(ts.to_rfc3339(), "2025-12-31T23:59:00+00:00");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn parse_tart_image_created_at_reports_not_found() {
        let payload = "[]";
        let err = parse_tart_image_created_at(payload, "missing").unwrap_err();
        assert!(matches!(err, VmError::NotFound(name) if name == "missing"));
    }

    // ------------------------------------------------------------------
    // BI1: bootstrap-share staging (Cloud-VM-Bootstrap-Wire.plan.org §BI1)
    // ------------------------------------------------------------------

    fn bi1_sample_payload() -> ah_cloud_bootstrap::BootstrapPayload {
        use ah_cloud_bootstrap::{
            BootstrapPayload, CreatorCredential, EnrollmentDetails, EnrollmentMethod,
        };
        let creator = CreatorCredential {
            ssh_authorized_key: "ssh-ed25519 AAAAC3example".to_string(),
            ssh_from_cidrs: vec!["203.0.113.0/24".to_string()],
            ssh_user: "admin".to_string(),
            purpose: "test".to_string(),
        };
        let enrollment = EnrollmentDetails {
            server_url: "https://ap.example.com".to_string(),
            fleet_url: None,
            server_spiffe_id: "spiffe://example.org/ah/serve".to_string(),
            server_tls_pin_sha256: "0a1b2c3d".to_string(),
            method: EnrollmentMethod::JwtToken,
            token: Some("eyJ.test.token".to_string()),
            token_jti: Some("01HVZK74E8".to_string()),
            token_expires_at: Some("2026-06-10T13:15:00Z".to_string()),
            iid_attestor: None,
            feature_set_hint: vec![],
        };
        BootstrapPayload::new("ah-vm-tart-bi1-test", "acme", "prod", creator, enrollment)
    }

    /// BI1's required Tart integration test (per the plan-org). Does
    /// NOT boot a VM; only verifies the bootstrap-share staging side of
    /// `create_vm_with_bootstrap`.
    #[test]
    #[serial_test::parallel(env)]
    fn tart_provision_writes_bootstrap_share_dir() {
        let staging = tempfile::tempdir().expect("tempdir");
        let orch = TartOrchestrator::for_test_no_tart_binary();
        orch.set_bootstrap_stage_parent(staging.path().to_path_buf());

        let payload = bi1_sample_payload();
        let vm_id = "ah-vm-tart-bi1-test".to_string();
        orch.stage_bootstrap_share(&vm_id, &payload).expect("stage");

        // (1) per-VM tempdir was created with the conventional name.
        let dir = orch.bootstrap_share_dir_for(&vm_id).expect("share dir recorded");
        assert!(dir.exists() && dir.is_dir(), "share dir missing");
        assert!(
            dir.to_string_lossy().contains(&vm_id),
            "share dir name lacks vm_id: {}",
            dir.display()
        );

        // (2) bootstrap.json present with mode 0444.
        let json = dir.join("bootstrap.json");
        assert!(json.exists(), "bootstrap.json missing");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&json).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o444, "bootstrap.json mode != 0444");
        }
        // The content round-trips back to the original payload.
        let bytes = std::fs::read(&json).expect("read bootstrap.json");
        let back: ah_cloud_bootstrap::BootstrapPayload =
            serde_json::from_slice(&bytes).expect("parse");
        assert_eq!(back, payload);

        // (3) recorded argv has the canonical virtio-fs flag shape.
        let argv = orch.bootstrap_argv_for(&vm_id).expect("argv recorded");
        let expected = format!(
            "--mount type=virtio-fs,tag=ah-bootstrap,source={},ro=true",
            dir.display()
        );
        assert_eq!(argv, expected, "argv mismatch");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn tart_delete_vm_clears_bootstrap_share() {
        // Repeat the staging then exercise delete_vm's cleanup branch.
        let staging = tempfile::tempdir().expect("tempdir");
        let orch = TartOrchestrator::for_test_no_tart_binary();
        orch.set_bootstrap_stage_parent(staging.path().to_path_buf());
        let payload = bi1_sample_payload();
        let vm_id = "ah-vm-tart-bi1-delete-test".to_string();
        orch.stage_bootstrap_share(&vm_id, &payload).expect("stage");
        let dir = orch.bootstrap_share_dir_for(&vm_id).expect("share dir");
        assert!(dir.exists());
        // delete_vm here exercises the cleanup branch; the `tart delete`
        // subprocess call is best-effort and silent on absent binary, so
        // we don't expect the call to fail.
        let _ = orch.delete_vm(&vm_id, false);
        assert!(orch.bootstrap_share_dir_for(&vm_id).is_none());
        assert!(orch.bootstrap_argv_for(&vm_id).is_none());
        assert!(!dir.exists(), "share dir should be cleaned up");
    }

    #[test]
    #[serial_test::parallel(env)]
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
