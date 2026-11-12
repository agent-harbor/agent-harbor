// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! UTM VM orchestrator backend for Apple Silicon macOS hosts (Windows-ARM
//! guests).
//!
//! [`UtmOrchestrator`] manages a Windows-on-ARM virtual machine on Apple
//! Silicon via the [`utmctl`] CLI (`/Applications/UTM.app/Contents/MacOS/
//! utmctl`, also installed onto `$PATH` by the UTM Homebrew cask). It is
//! the AH-side counterpart of the Nim `UtmBackend` (see
//! `metacraft-labs/vm-harness/src/vm_harness/backends/utm.nim`) and matches
//! that implementation's external command sequence one-for-one so output
//! artifacts pass the cross-language byte-identical-output gate.
//!
//! [`utmctl`]: https://github.com/utmapp/UTM
//!
//! # Golden bundle requirement
//!
//! UTM does NOT have an OCI registry equivalent of Tart's `tart pull`.
//! Instead, the backend assumes a *pre-built* golden UTM bundle (typically
//! `ah-windows-arm-base`) is already registered with UTM on the host. The
//! bundle is built once via the M3 provisioning recipe (or whatever
//! consumer-supplied recipe) and then cloned per gate. This backend's
//! `provision_baseline` step only *verifies* the golden is registered; it
//! does not build it.
//!
//! # Transport
//!
//! SSH over UTM's user-mode networking, with `sshpass -f <fifo>` so the
//! autounattend-configured admin password never appears in argv. The Windows
//! ARM guest runs the built-in OpenSSH service from Windows 11; the in-guest
//! Tier-1 runner is the vendored `windows.ps1` (see [`GUEST_WINDOWS_SCRIPT`]).
//!
//! # Two-tier lifecycle
//!
//! - **Session** ([`VmOrchestrator::provision_baseline`]): `utmctl status
//!   <golden>` (must succeed) + reap stale `ah-vm-utm-windows-*` ephemerals.
//! - **Per-gate** ([`VmOrchestrator::revert_to_baseline`]): `utmctl stop
//!   --force <eph> && utmctl delete <eph> && utmctl clone <golden> --name
//!   <eph> && utmctl start --hide <eph>` followed by an IP poll and an SSH
//!   readiness probe. Target wall-clock ≤20s (local APFS copy-on-write is
//!   fast).
//!
//! # Test status
//!
//! Full integration smoke tests require the AH-branded Windows-ARM golden
//! bundle from M3 (`ah-windows-arm-base`) on a Mac with UTM installed.
//! Until M3 ships, the matching test in
//! `tests/utm_integration.rs` is `pending` (skips with a log line).

use ah_process_output::{ReliableOutput, ReliableWaitWithOutput};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::{
    ExecOptions, ExecResult, SshEndpoint, VmCreateOptions, VmError, VmId, VmInfo, VmOrchestrator,
    VmState,
};

// ---------------------------------------------------------------------------
// Constants matching the Nim reference (`utm.nim`).
// ---------------------------------------------------------------------------

/// Default golden UTM bundle name. Matches the AH M3 provisioning recipe.
pub const DEFAULT_GOLDEN_BUNDLE_NAME: &str = "ah-windows-arm-base";

/// Default ephemeral name prefix used by `provision_baseline` reaping.
pub const DEFAULT_EPHEMERAL_PREFIX: &str = "ah-vm-utm-windows";

/// Default admin user inside the Windows-ARM golden.
pub const DEFAULT_ADMIN_USER: &str = "admin";

/// Default admin password inside the Windows-ARM golden. Override per
/// instance via [`UtmOrchestrator::set_credentials`] for non-default
/// goldens; the password is *not* secret since the guest is a disposable
/// per-gate clone listening only on UTM's NAT.
pub const DEFAULT_ADMIN_PASSWORD: &str = "ah-windows-arm";

/// Vendored Tier-1 in-guest PowerShell runner, embedded at compile time.
///
/// Same source-of-truth as `metacraft-labs/vm-harness/guest-scripts/
/// windows.ps1`. Vendored (rather than `include_str!`-ing across a workspace
/// boundary) to keep the AH crate self-contained.
pub const GUEST_WINDOWS_SCRIPT: &str = include_str!("guest_scripts/windows.ps1");

// ---------------------------------------------------------------------------
// UtmOrchestrator
// ---------------------------------------------------------------------------

/// Parsed row from `utmctl list`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UtmListEntry {
    /// Canonical UUID (36 chars with 4 hyphens).
    pub uuid: String,
    /// `stopped`, `starting`, `started`, …
    pub status: String,
    /// Bundle/VM display name (may contain whitespace).
    pub name: String,
}

/// UTM VM orchestrator for Apple Silicon macOS hosts (Windows-ARM guests).
pub struct UtmOrchestrator {
    utmctl_cmd: String,
    sshpass_cmd: String,
    ssh_cmd: String,
    scp_cmd: String,
    golden_bundle_name: Mutex<String>,
    ephemeral_prefix: String,
    ssh_user: Mutex<String>,
    ssh_password: Mutex<String>,
    ssh_port: u16,
    boot_timeout_sec: u64,
    ssh_ready_timeout_sec: u64,
    start_timeout_sec: u64,
    ephemeral_ips: Mutex<HashMap<String, String>>,
}

impl UtmOrchestrator {
    /// Construct a UtmOrchestrator with defaults matching the M3 recipe.
    ///
    /// # Errors
    ///
    /// - [`VmError::NotAvailable`] if `utmctl` is not on `$PATH`.
    pub fn new() -> Result<Self, VmError> {
        let utmctl_cmd = resolve_utmctl_path()?;
        Ok(Self {
            utmctl_cmd,
            sshpass_cmd: "sshpass".to_string(),
            ssh_cmd: "ssh".to_string(),
            scp_cmd: "scp".to_string(),
            golden_bundle_name: Mutex::new(DEFAULT_GOLDEN_BUNDLE_NAME.to_string()),
            ephemeral_prefix: DEFAULT_EPHEMERAL_PREFIX.to_string(),
            ssh_user: Mutex::new(DEFAULT_ADMIN_USER.to_string()),
            ssh_password: Mutex::new(DEFAULT_ADMIN_PASSWORD.to_string()),
            ssh_port: 22,
            boot_timeout_sec: 180,
            ssh_ready_timeout_sec: 180,
            start_timeout_sec: 60,
            ephemeral_ips: Mutex::new(HashMap::new()),
        })
    }

    /// Override the golden bundle name (or UUID — `utmctl` accepts either).
    pub fn set_golden_bundle_name(&self, name: &str) {
        if let Ok(mut g) = self.golden_bundle_name.lock() {
            *g = name.to_string();
        }
    }

    /// Override the SSH credentials used for the cloned ephemeral.
    pub fn set_credentials(&self, user: &str, password: &str) {
        if let Ok(mut u) = self.ssh_user.lock() {
            *u = user.to_string();
        }
        if let Ok(mut p) = self.ssh_password.lock() {
            *p = password.to_string();
        }
    }

    fn user(&self) -> String {
        self.ssh_user
            .lock()
            .map(|s| s.clone())
            .unwrap_or_else(|_| DEFAULT_ADMIN_USER.to_string())
    }

    fn password(&self) -> String {
        self.ssh_password
            .lock()
            .map(|s| s.clone())
            .unwrap_or_else(|_| DEFAULT_ADMIN_PASSWORD.to_string())
    }

    fn golden(&self) -> String {
        self.golden_bundle_name.lock().map(|s| s.clone()).unwrap_or_default()
    }

    fn run_utmctl(
        &self,
        args: &[&str],
        timeout: Duration,
    ) -> Result<std::process::Output, VmError> {
        run_with_timeout(Command::new(&self.utmctl_cmd).args(args), timeout)
    }

    fn try_list_utm_vms(&self) -> Result<Vec<UtmListEntry>, VmError> {
        let out = self.run_utmctl(&["list"], Duration::from_secs(30))?;
        if !out.status.success() {
            return Err(VmError::OperationFailed(format!(
                "utmctl list failed: {}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )));
        }
        Ok(parse_utm_list_output(&String::from_utf8_lossy(&out.stdout)))
    }

    /// `utmctl list` parsed via [`parse_utm_list_output`]. This legacy
    /// convenience remains best-effort; destructive inventory callers use
    /// the fallible [`VmOrchestrator::list_images`] path.
    pub fn list_utm_vms(&self) -> Vec<UtmListEntry> {
        self.try_list_utm_vms().unwrap_or_default()
    }

    /// `utmctl status <ident>`. Returns the trimmed status string or empty.
    pub fn status_utm_vm(&self, ident: &str) -> String {
        let out = match self.run_utmctl(&["status", ident], Duration::from_secs(30)) {
            Ok(o) if o.status.success() => o,
            _ => return String::new(),
        };
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// `utmctl stop --force <ident>`. Best-effort; never returns an error.
    pub fn stop_utm_vm(&self, ident: &str) {
        let _ = self.run_utmctl(&["stop", "--force", ident], Duration::from_secs(60));
    }

    /// `utmctl delete <ident>`. Best-effort.
    pub fn delete_utm_vm(&self, ident: &str) {
        let _ = self.run_utmctl(&["delete", ident], Duration::from_secs(60));
    }

    /// `utmctl clone <src> --name <eph>`. Raises on failure.
    pub fn clone_utm_vm(&self, src_ident: &str, ephemeral: &str) -> Result<(), VmError> {
        let out = self.run_utmctl(
            &["clone", src_ident, "--name", ephemeral],
            Duration::from_secs(300),
        )?;
        if out.status.success() {
            Ok(())
        } else {
            Err(VmError::OperationFailed(format!(
                "utmctl clone {src_ident} --name {ephemeral} failed: {}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )))
        }
    }

    /// `utmctl start --hide <ident>`. `--hide` keeps the UTM window from
    /// popping up during a headless harness run.
    pub fn start_utm_vm(&self, ident: &str) -> Result<(), VmError> {
        let out = self.run_utmctl(
            &["start", "--hide", ident],
            Duration::from_secs(self.start_timeout_sec),
        )?;
        if out.status.success() {
            Ok(())
        } else {
            Err(VmError::OperationFailed(format!(
                "utmctl start --hide {ident} failed (exit {}): {}{}",
                out.status,
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )))
        }
    }

    /// `utmctl ip-address <ident>` parsed via [`parse_ip_address_output`].
    pub fn utm_ip_address(&self, ident: &str) -> Vec<String> {
        let out = match self.run_utmctl(&["ip-address", ident], Duration::from_secs(15)) {
            Ok(o) if o.status.success() => o,
            _ => return Vec::new(),
        };
        parse_ip_address_output(&String::from_utf8_lossy(&out.stdout))
    }

    /// Poll `utm_ip_address` until a routable IP appears or we time out.
    pub fn wait_for_utm_ip(&self, ident: &str, timeout_sec: u64) -> Result<String, VmError> {
        let deadline = Instant::now() + Duration::from_secs(timeout_sec);
        while Instant::now() < deadline {
            for ip in self.utm_ip_address(ident) {
                if is_likely_host_reachable(&ip) {
                    return Ok(ip);
                }
            }
            thread::sleep(Duration::from_secs(2));
        }
        Err(VmError::Timeout)
    }

    /// Poll `ssh ... cmd /c echo ready` until exit-zero or timeout.
    pub fn wait_for_ssh_ready(&self, host: &str, timeout_sec: u64) -> bool {
        let pwd_file = match write_password_file(&self.password()) {
            Ok(p) => p,
            Err(_) => return false,
        };
        let port_str = self.ssh_port.to_string();
        let user_host = format!("{}@{}", self.user(), host);
        let deadline = Instant::now() + Duration::from_secs(timeout_sec);
        let pwd_str = pwd_file.to_string_lossy().to_string();
        let result = (|| {
            while Instant::now() < deadline {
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
                    "ConnectTimeout=15",
                    "-p",
                    &port_str,
                    &user_host,
                    "cmd",
                    "/c",
                    "echo",
                    "ready",
                ];
                let res = run_with_timeout(
                    Command::new(&self.sshpass_cmd).args(args),
                    Duration::from_secs(20),
                );
                if let Ok(out) = res {
                    if out.status.success()
                        && String::from_utf8_lossy(&out.stdout).contains("ready")
                    {
                        return true;
                    }
                }
                thread::sleep(Duration::from_secs(3));
            }
            false
        })();
        let _ = std::fs::remove_file(&pwd_file);
        result
    }
}

// ---------------------------------------------------------------------------
// VmOrchestrator impl
// ---------------------------------------------------------------------------

impl VmOrchestrator for UtmOrchestrator {
    fn id(&self) -> &'static str {
        "utm-windows-arm"
    }

    fn name(&self) -> &'static str {
        "UTM (Windows ARM guest)"
    }

    fn supported_platforms(&self) -> &'static [&'static str] {
        &["macos"]
    }

    fn is_available(&self) -> bool {
        if !cfg!(target_os = "macos") {
            return false;
        }
        let utm_ok = self
            .run_utmctl(&["list"], Duration::from_secs(15))
            .map(|o| o.status.success())
            .unwrap_or(false);
        if !utm_ok {
            return false;
        }
        let sshpass = run_with_timeout(
            Command::new(&self.sshpass_cmd).arg("-V"),
            Duration::from_secs(10),
        );
        match sshpass {
            Ok(out) => format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )
            .to_lowercase()
            .contains("ssh"),
            Err(_) => false,
        }
    }

    fn list_images(&self) -> Result<Vec<String>, VmError> {
        // UTM has no OCI image concept; the "images" are the registered
        // bundles whose names start with "ah-windows-arm" or similar.
        Ok(self.try_list_utm_vms()?.into_iter().map(|e| e.name).collect())
    }

    fn create_vm(&self, opts: &VmCreateOptions) -> Result<VmId, VmError> {
        // UTM's idiom is "clone the golden". A bare `create_vm` clones.
        let name = opts.name.unwrap_or("ah-vm-utm").to_string();
        if self.list_utm_vms().iter().any(|e| e.name == name) {
            return Err(VmError::AlreadyExists(name));
        }
        let golden = if opts.image.is_empty() {
            self.golden()
        } else {
            opts.image.to_string()
        };
        self.clone_utm_vm(&golden, &name)?;
        Ok(name)
    }

    fn start_vm(&self, vm: &VmId) -> Result<(), VmError> {
        self.start_utm_vm(vm)?;
        let ip = self.wait_for_utm_ip(vm, self.boot_timeout_sec)?;
        if !self.wait_for_ssh_ready(&ip, self.ssh_ready_timeout_sec) {
            self.stop_utm_vm(vm);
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
        self.stop_utm_vm(vm);
        Ok(())
    }

    fn delete_vm(&self, vm: &VmId, _force: bool) -> Result<(), VmError> {
        self.stop_utm_vm(vm);
        self.delete_utm_vm(vm);
        if let Ok(mut ips) = self.ephemeral_ips.lock() {
            ips.remove(vm);
        }
        Ok(())
    }

    fn get_vm(&self, vm: &VmId) -> Result<VmInfo, VmError> {
        let entries = self.list_utm_vms();
        let entry = entries
            .into_iter()
            .find(|e| e.name == *vm || e.uuid == *vm)
            .ok_or_else(|| VmError::NotFound(vm.clone()))?;
        let state = match entry.status.to_lowercase().as_str() {
            "started" | "starting" => VmState::Running,
            "stopped" | "suspended" => VmState::Stopped,
            "paused" => VmState::Paused,
            _ => VmState::Error,
        };
        let ssh_endpoint =
            self.ephemeral_ips.lock().ok().and_then(|ips| ips.get(vm).cloned()).map(|host| {
                SshEndpoint {
                    host,
                    port: self.ssh_port,
                    user: self.user(),
                    identity_file: None,
                }
            });
        Ok(VmInfo {
            id: entry.uuid,
            name: entry.name,
            state,
            arch: Some("aarch64".to_string()),
            os: Some("windows".to_string()),
            ssh_endpoint,
        })
    }

    fn list_vms(&self) -> Result<Vec<VmInfo>, VmError> {
        let mut out = Vec::new();
        for entry in self.list_utm_vms() {
            if let Ok(info) = self.get_vm(&entry.name) {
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
        // Build a `cmd.exe /c "set K=V & set K2=V2 & <cmd>"` line.
        let mut inner = String::new();
        for (k, v) in &opts.env {
            inner.push_str("set \"");
            inner.push_str(k);
            inner.push('=');
            inner.push_str(&v.replace('"', "\"\""));
            inner.push_str("\" & ");
        }
        for (i, a) in cmd.iter().enumerate() {
            if i > 0 {
                inner.push(' ');
            }
            if a.is_empty() {
                inner.push_str("\"\"");
            } else if a.contains(' ') || a.contains('\t') || a.contains('"') {
                inner.push('"');
                inner.push_str(&a.replace('"', "\"\""));
                inner.push('"');
            } else {
                inner.push_str(a);
            }
        }
        let remote_cmd = format!("cmd /c \"{inner}\"");
        let pwd_file = write_password_file(&self.password())?;
        let port_str = self.ssh_port.to_string();
        let user_host = format!("{}@{}", self.user(), host);
        let pwd_str = pwd_file.to_string_lossy().to_string();
        let args: Vec<&str> = vec![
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
            "ConnectTimeout=15",
            "-p",
            &port_str,
            &user_host,
            &remote_cmd,
        ];
        let res = run_with_timeout(
            Command::new(&self.sshpass_cmd).args(&args),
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
        scp_copy(
            self,
            &host,
            &host_path.to_string_lossy(),
            guest_path,
            true,
            recursive,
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
        scp_copy(
            self,
            &host,
            guest_path,
            &host_path.to_string_lossy(),
            false,
            true,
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
            user: self.user(),
            identity_file: None,
        })
    }

    fn provision_baseline(&self, source_image: Option<&str>) -> Result<(), VmError> {
        if let Some(img) = source_image {
            if !img.is_empty() {
                self.set_golden_bundle_name(img);
            }
        }
        let golden = self.golden();
        if golden.is_empty() {
            return Err(VmError::OperationFailed(
                "UtmOrchestrator: no golden bundle configured".to_string(),
            ));
        }
        let status = self.status_utm_vm(&golden);
        if status.is_empty() {
            return Err(VmError::OperationFailed(format!(
                "UtmOrchestrator: golden bundle '{golden}' is not registered with UTM. \
                 Build it via the M3 provisioning recipe and import the resulting \
                 .utm bundle into UTM (double-click in Finder)."
            )));
        }
        // Reap stale ephemerals from prior runs.
        for entry in self.list_utm_vms() {
            if entry.name.starts_with(&self.ephemeral_prefix) {
                self.stop_utm_vm(&entry.uuid);
                self.delete_utm_vm(&entry.uuid);
            }
        }
        Ok(())
    }

    fn revert_to_baseline(
        &self,
        baseline_name: &str,
        create_opts: &VmCreateOptions,
    ) -> Result<VmId, VmError> {
        let _ = baseline_name;
        let ephemeral = format!(
            "{}-{}-{}",
            self.ephemeral_prefix,
            SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0),
            std::process::id()
        );
        for entry in self.list_utm_vms() {
            if entry.name == ephemeral {
                self.stop_utm_vm(&entry.uuid);
                self.delete_utm_vm(&entry.uuid);
            }
        }
        let golden = if !create_opts.image.is_empty() {
            create_opts.image.to_string()
        } else {
            self.golden()
        };
        self.clone_utm_vm(&golden, &ephemeral)?;
        if let Err(e) = self.start_utm_vm(&ephemeral) {
            self.delete_utm_vm(&ephemeral);
            return Err(e);
        }
        let ip = match self.wait_for_utm_ip(&ephemeral, self.boot_timeout_sec) {
            Ok(ip) => ip,
            Err(e) => {
                self.stop_utm_vm(&ephemeral);
                self.delete_utm_vm(&ephemeral);
                return Err(e);
            }
        };
        if !self.wait_for_ssh_ready(&ip, self.ssh_ready_timeout_sec) {
            self.stop_utm_vm(&ephemeral);
            self.delete_utm_vm(&ephemeral);
            return Err(VmError::SshFailed(format!(
                "UtmOrchestrator: SSH did not become ready on {ip} within {}s",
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
    // UTM does not expose incremental snapshots through `utmctl`. The cross-
    // backend convention (per the M30 spec) is "snapshot = `utmctl clone <vm>
    // --name <vm>-snap-<name>`" and "restore = stop+delete working VM, then
    // clone from the named snap back to `<vm>`". This mirrors the Tart
    // implementation so consumers see uniform semantics.
    // -----------------------------------------------------------------------

    fn snapshot(&self, vm: &VmId, name: &str) -> Result<String, VmError> {
        let snap_id = format!("{vm}-snap-{name}");
        if self.list_utm_vms().iter().any(|e| e.name == snap_id) {
            return Err(VmError::AlreadyExists(snap_id));
        }
        self.clone_utm_vm(vm, &snap_id)?;
        Ok(snap_id)
    }

    fn restore_snapshot(&self, vm: &VmId, snapshot: &str) -> Result<(), VmError> {
        let derived = format!("{vm}-snap-{snapshot}");
        let entries = self.list_utm_vms();
        let snap_id = if entries.iter().any(|e| e.name == snapshot) {
            snapshot.to_string()
        } else if entries.iter().any(|e| e.name == derived) {
            derived
        } else {
            return Err(VmError::NotFound(format!(
                "snapshot '{snapshot}' not found for VM '{vm}'"
            )));
        };
        // Tear down the working clone (best-effort) and re-clone from the snap.
        self.stop_utm_vm(vm);
        self.delete_utm_vm(vm);
        if let Ok(mut ips) = self.ephemeral_ips.lock() {
            ips.remove(vm);
        }
        self.clone_utm_vm(&snap_id, vm)
    }

    fn list_snapshots(&self, vm: &VmId) -> Result<Vec<String>, VmError> {
        let prefix = format!("{vm}-snap-");
        Ok(self
            .list_utm_vms()
            .into_iter()
            .filter_map(|e| e.name.strip_prefix(&prefix).map(|s| s.to_string()))
            .collect())
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

fn resolve_utmctl_path() -> Result<String, VmError> {
    let out = Command::new("utmctl")
        .arg("list")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .reliable_output()
        .map_err(|_| VmError::NotAvailable("utmctl not found in PATH"))?;
    // `utmctl list` exits non-zero if the UTM app isn't running yet on some
    // installs; the binary's mere existence is enough for `is_available()`
    // to negotiate the rest.
    let _ = out;
    Ok("utmctl".to_string())
}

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

fn write_password_file(password: &str) -> Result<PathBuf, VmError> {
    let now_ns = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let path =
        std::env::temp_dir().join(format!("ah-vm-utm-pwd-{}-{}", std::process::id(), now_ns));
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

fn scp_copy(
    o: &UtmOrchestrator,
    host: &str,
    src: &str,
    dest: &str,
    to_guest: bool,
    recursive: bool,
) -> Result<(), VmError> {
    let pwd_file = write_password_file(&o.password())?;
    let port_str = o.ssh_port.to_string();
    let user_host_src = if to_guest {
        None
    } else {
        Some(format!("{}@{}:{}", o.user(), host, src))
    };
    let user_host_dest = if to_guest {
        Some(format!("{}@{}:{}", o.user(), host, dest))
    } else {
        None
    };
    let pwd_str = pwd_file.to_string_lossy().to_string();
    let mut args: Vec<String> = vec![
        "-f".to_string(),
        pwd_str,
        o.scp_cmd.clone(),
        "-o".to_string(),
        "StrictHostKeyChecking=no".to_string(),
        "-o".to_string(),
        "UserKnownHostsFile=/dev/null".to_string(),
        "-o".to_string(),
        "GlobalKnownHostsFile=/dev/null".to_string(),
        "-o".to_string(),
        "LogLevel=ERROR".to_string(),
        "-o".to_string(),
        "ConnectTimeout=15".to_string(),
        "-P".to_string(),
        port_str,
    ];
    if recursive {
        args.push("-r".to_string());
    }
    if to_guest {
        args.push(src.to_string());
        args.push(user_host_dest.unwrap());
    } else {
        args.push(user_host_src.unwrap());
        args.push(dest.to_string());
    }
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let res = run_with_timeout(
        Command::new(&o.sshpass_cmd).args(&arg_refs),
        Duration::from_secs(600),
    );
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

/// Pure parser for `utmctl list`'s tabular output.
///
/// `utmctl` prints a header (`UUID Status Name`) followed by zero-or-more
/// rows. On hosts where the screen is locked or UTM emits `Error from
/// event` warnings the warnings land on stderr; we tolerate any line that
/// doesn't have a UUID-shaped first token. The UUID is the canonical 36-
/// character form with four hyphens.
pub fn parse_utm_list_output(raw: &str) -> Vec<UtmListEntry> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with("UUID") {
            continue;
        }
        // Skip known utmctl stderr noise.
        if line.starts_with("Error from event")
            || line.starts_with("NOTE:")
            || line.starts_with("Warning:")
        {
            continue;
        }
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 3 {
            continue;
        }
        if parts[0].len() != 36 {
            continue;
        }
        if parts[0].matches('-').count() != 4 {
            continue;
        }
        let name = parts[2..].join(" ");
        out.push(UtmListEntry {
            uuid: parts[0].to_string(),
            status: parts[1].to_string(),
            name,
        });
    }
    out
}

/// Parse `utmctl ip-address` output (one IP per line; ignore stderr noise).
pub fn parse_ip_address_output(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let line = line.trim();
        if line.is_empty()
            || line.starts_with("Error")
            || line.starts_with("NOTE:")
            || line.starts_with("Warning:")
        {
            continue;
        }
        if let Some(first) = line.split_whitespace().next() {
            if first.contains('.') || first.contains(':') {
                out.push(first.to_string());
            }
        }
    }
    out
}

/// Heuristic: is the IP usable from the host?
fn is_likely_host_reachable(ip: &str) -> bool {
    if ip.is_empty() {
        return false;
    }
    if ip.starts_with("fe80") {
        return false;
    }
    if ip == "127.0.0.1" || ip == "::1" {
        return false;
    }
    if ip.contains('.') {
        if ip.starts_with("169.254.") || ip.starts_with("0.") {
            return false;
        }
        return ip.matches('.').count() == 3;
    }
    ip.contains(':')
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn utm_image_inventory_and_probe_propagate_list_failure() {
        let temp = tempfile::tempdir().expect("create UTM inventory fixture");
        let utmctl = temp.path().join("utmctl");
        ah_test_process_tree::write_executable(
            &utmctl,
            "#!/bin/sh\nprintf 'synthetic utmctl list failure\\n' >&2\nexit 17\n",
        )
        .expect("write failing UTM fixture");
        let orch = UtmOrchestrator {
            utmctl_cmd: utmctl.to_string_lossy().into_owned(),
            sshpass_cmd: "sshpass".to_string(),
            ssh_cmd: "ssh".to_string(),
            scp_cmd: "scp".to_string(),
            golden_bundle_name: Mutex::new(DEFAULT_GOLDEN_BUNDLE_NAME.to_string()),
            ephemeral_prefix: DEFAULT_EPHEMERAL_PREFIX.to_string(),
            ssh_user: Mutex::new(DEFAULT_ADMIN_USER.to_string()),
            ssh_password: Mutex::new(DEFAULT_ADMIN_PASSWORD.to_string()),
            ssh_port: 22,
            boot_timeout_sec: 1,
            ssh_ready_timeout_sec: 1,
            start_timeout_sec: 1,
            ephemeral_ips: Mutex::new(HashMap::new()),
        };

        let inventory_error = orch
            .list_images()
            .expect_err("failed UTM inventory must not become an empty list");
        let probe_error = orch
            .image_exists("ah-project-image")
            .expect_err("failed UTM probe must not become authoritative absence");
        let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("target/test-logs/ah-vm-utm");
        std::fs::create_dir_all(&log_dir).expect("create UTM test log directory");
        let log_path = log_dir.join(format!(
            "utm-image-inventory-fails-closed-{}-{}.log",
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
            .expect("create unique UTM test log");
        writeln!(
            log,
            "inventory_error={inventory_error:#}\nprobe_error={probe_error:#}"
        )
        .expect("write UTM test log");
        let log_size = log.metadata().map(|metadata| metadata.len()).unwrap_or(0);
        assert!(
            matches!(inventory_error, VmError::OperationFailed(_))
                && matches!(probe_error, VmError::OperationFailed(_)),
            "UTM inventory uncertainty must remain an error; log={} ({log_size} bytes)",
            log_path.display()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_utm_list_output_basic() {
        let raw = "UUID                                 Status  Name\n\
                   12345678-1234-1234-1234-123456789012 started ah-windows-arm-base\n\
                   abcdefab-cdef-abcd-efab-cdefabcdefab stopped my other vm\n";
        let entries = parse_utm_list_output(raw);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].uuid, "12345678-1234-1234-1234-123456789012");
        assert_eq!(entries[0].status, "started");
        assert_eq!(entries[0].name, "ah-windows-arm-base");
        assert_eq!(entries[1].name, "my other vm");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_utm_list_output_ignores_noise() {
        let raw = "Error from event blah blah\n\
                   UUID Status Name\n\
                   NOTE: some note\n\
                   not-a-uuid stopped foo\n\
                   12345678-1234-1234-1234-123456789012 started ok-vm\n";
        let entries = parse_utm_list_output(raw);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "ok-vm");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_ip_address_output() {
        let raw = "192.168.64.10\n\
                   fe80::1234%en0\n\
                   Error: something bad\n\
                   \n";
        let ips = parse_ip_address_output(raw);
        assert_eq!(ips, vec!["192.168.64.10", "fe80::1234%en0"]);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_is_likely_host_reachable() {
        assert!(is_likely_host_reachable("192.168.64.10"));
        assert!(!is_likely_host_reachable(""));
        assert!(!is_likely_host_reachable("127.0.0.1"));
        assert!(!is_likely_host_reachable("169.254.1.2"));
        assert!(!is_likely_host_reachable("fe80::1"));
        assert!(is_likely_host_reachable("2001:db8::1"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_guest_windows_script_embedded() {
        // Smoke-test: the vendored guest script is non-empty PowerShell.
        assert!(!GUEST_WINDOWS_SCRIPT.is_empty());
        assert!(
            GUEST_WINDOWS_SCRIPT.contains("param") || GUEST_WINDOWS_SCRIPT.contains("#"),
            "windows.ps1 should look like a PowerShell script"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_utm_orchestrator_is_send_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<UtmOrchestrator>();
    }
}
