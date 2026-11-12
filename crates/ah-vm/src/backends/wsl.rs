// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WSL2 VM orchestrator backend for Windows hosts (Linux guests).
//!
//! [`WslOrchestrator`] manages throwaway WSL2 distributions on Windows hosts
//! via `wsl.exe`. It is the AH-side counterpart of the Nim `WslBackend` (see
//! `metacraft-labs/vm-harness/src/vm_harness/backends/wsl.nim`) and mirrors
//! its external command sequence one-for-one so output artifacts pass the
//! cross-language byte-identical-output gate.
//!
//! # Throwaway-distro reset pattern
//!
//! WSL has no "snapshot" concept. The reset mechanism used here is the
//! reprobuild M69 throwaway-distro pattern: `wsl --import` a fresh distro
//! from a cached rootfs tarball, exec inside it, then `wsl --terminate &&
//! wsl --unregister` between gates. The result is a brand-new distro with
//! the tarball's filesystem state, ready for the next gate.
//!
//! # Two-tier lifecycle
//!
//! - **Session** ([`VmOrchestrator::provision_baseline`]): assert the rootfs
//!   tarball exists at the configured path. Downloading the tarball is the
//!   caller's responsibility (the reprobuild WSL runner does this in
//!   PowerShell via `Invoke-WebRequest`).
//! - **Per-gate** ([`VmOrchestrator::revert_to_baseline`]): `wsl
//!   --terminate` + `wsl --unregister` the old throwaway distro, then
//!   `wsl --import <new-name> <install-dir> <tarball>` a fresh one. Target
//!   wall-clock ≤45s.
//!
//! # Test status
//!
//! Smoke tests require a Windows host with WSL2 enabled. Mac/Linux runs of
//! the AH test suite skip the smoke test with a log line; full validation
//! happens on the Windows-host fleet members of M27.

use ah_process_output::ReliableOutput;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::{
    ExecOptions, ExecResult, SshEndpoint, VmCreateOptions, VmError, VmId, VmInfo, VmOrchestrator,
    VmState,
};

// ---------------------------------------------------------------------------
// Constants matching the Nim reference (`wsl.nim`).
// ---------------------------------------------------------------------------

/// Default name prefix for throwaway distros.
pub const DEFAULT_DISTRO_PREFIX: &str = "ah-vm-wsl";

/// Default directory under which throwaway distros' VHDs are written.
///
/// Matches the reprobuild M69 install root. Overridable via
/// [`WslOrchestrator::set_install_root`].
pub const DEFAULT_INSTALL_ROOT_DIR: &str = "D:\\metacraft\\wsl-m69-posix-state";

/// Default path to the cached Ubuntu rootfs tarball.
///
/// Matches the reprobuild M69 cache path. Overridable via
/// [`WslOrchestrator::set_rootfs_tarball_path`].
pub const DEFAULT_ROOTFS_TARBALL_PATH: &str =
    "D:\\metacraft\\wsl-m69-posix-cache\\ubuntu-jammy-wsl-amd64-ubuntu22.04lts.rootfs.tar.gz";

/// Default user inside a freshly-imported Ubuntu rootfs (no users yet, only
/// root).
pub const DEFAULT_USER: &str = "root";

/// Vendored Tier-1 in-guest POSIX runner script, embedded at compile time.
///
/// Same source-of-truth as [`crate::backends::tart::GUEST_POSIX_SCRIPT`].
/// Re-exported here so consumers reaching for the WSL-specific shim don't
/// need to depend on the Tart module.
pub const GUEST_POSIX_SCRIPT: &str = include_str!("guest_scripts/posix.sh");

// ---------------------------------------------------------------------------
// WslOrchestrator
// ---------------------------------------------------------------------------

/// WSL2 VM orchestrator for Windows hosts (Linux guests).
pub struct WslOrchestrator {
    distro_prefix: String,
    rootfs_tarball_path: Mutex<String>,
    install_root_dir: Mutex<String>,
    default_user: String,
    /// Distro name → install dir, for cleanup.
    active_distros: Mutex<HashMap<String, String>>,
}

impl Default for WslOrchestrator {
    fn default() -> Self {
        Self::new()
    }
}

impl WslOrchestrator {
    /// Construct a WslOrchestrator with reprobuild-M69 defaults.
    ///
    /// Unlike Tart/UTM, this constructor does not probe for `wsl.exe`. On
    /// non-Windows hosts the orchestrator is still constructible but its
    /// `is_available()` returns `false` and all methods return
    /// [`VmError::NotAvailable`]. This matches the Nim backend's
    /// compile-conditional shape (the module compiles cleanly anywhere; the
    /// methods raise `BackendUnavailableError` on a non-Windows host).
    pub fn new() -> Self {
        Self {
            distro_prefix: DEFAULT_DISTRO_PREFIX.to_string(),
            rootfs_tarball_path: Mutex::new(DEFAULT_ROOTFS_TARBALL_PATH.to_string()),
            install_root_dir: Mutex::new(DEFAULT_INSTALL_ROOT_DIR.to_string()),
            default_user: DEFAULT_USER.to_string(),
            active_distros: Mutex::new(HashMap::new()),
        }
    }

    /// Override the rootfs tarball path.
    pub fn set_rootfs_tarball_path(&self, path: &str) {
        if let Ok(mut p) = self.rootfs_tarball_path.lock() {
            *p = path.to_string();
        }
    }

    /// Override the throwaway-distro install root.
    pub fn set_install_root(&self, dir: &str) {
        if let Ok(mut d) = self.install_root_dir.lock() {
            *d = dir.to_string();
        }
    }

    fn rootfs_tarball(&self) -> String {
        self.rootfs_tarball_path.lock().map(|p| p.clone()).unwrap_or_default()
    }

    fn install_root(&self) -> String {
        self.install_root_dir.lock().map(|d| d.clone()).unwrap_or_default()
    }

    /// `wsl --list --quiet`. Returns an empty vector on non-Windows hosts
    /// or when `wsl.exe` isn't on PATH.
    pub fn list_distros(&self) -> Vec<String> {
        if !cfg!(target_os = "windows") {
            return Vec::new();
        }
        let out = match Command::new("wsl.exe").args(["--list", "--quiet"]).reliable_output() {
            Ok(o) if o.status.success() => o,
            _ => return Vec::new(),
        };
        parse_wsl_list_quiet(&out.stdout)
    }

    /// `wsl --terminate <distro>`. Best-effort.
    pub fn terminate_distro(&self, distro: &str) {
        if !cfg!(target_os = "windows") {
            return;
        }
        let _ = Command::new("wsl.exe").args(["--terminate", distro]).reliable_output();
    }

    /// `wsl --unregister <distro>`. Best-effort.
    pub fn unregister_distro(&self, distro: &str) {
        if !cfg!(target_os = "windows") {
            return;
        }
        let _ = Command::new("wsl.exe").args(["--unregister", distro]).reliable_output();
    }

    /// `wsl --import <name> <install-dir> <rootfs-tarball> --version 2`.
    pub fn import_distro(&self, distro: &str) -> Result<(), VmError> {
        if !cfg!(target_os = "windows") {
            return Err(VmError::NotAvailable("wsl: not on a Windows host"));
        }
        let install_dir = format!("{}\\{}", self.install_root(), distro);
        std::fs::create_dir_all(&install_dir).map_err(VmError::Io)?;
        let tarball = self.rootfs_tarball();
        let out = Command::new("wsl.exe")
            .args(["--import", distro, &install_dir, &tarball, "--version", "2"])
            .reliable_output()
            .map_err(VmError::Io)?;
        if out.status.success() {
            if let Ok(mut active) = self.active_distros.lock() {
                active.insert(distro.to_string(), install_dir);
            }
            Ok(())
        } else {
            Err(VmError::OperationFailed(format!(
                "wsl --import {distro} failed: {}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )))
        }
    }
}

// ---------------------------------------------------------------------------
// VmOrchestrator impl
// ---------------------------------------------------------------------------

impl VmOrchestrator for WslOrchestrator {
    fn id(&self) -> &'static str {
        "wsl"
    }

    fn name(&self) -> &'static str {
        "WSL2"
    }

    fn supported_platforms(&self) -> &'static [&'static str] {
        &["windows"]
    }

    fn is_available(&self) -> bool {
        if !cfg!(target_os = "windows") {
            return false;
        }
        Command::new("wsl.exe")
            .arg("--status")
            .reliable_output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    fn list_images(&self) -> Result<Vec<String>, VmError> {
        // The only "image" WSL knows about (in this backend's worldview)
        // is the configured rootfs tarball.
        let rootfs = self.rootfs_tarball();
        match std::fs::metadata(&rootfs) {
            Ok(metadata) if metadata.is_file() => Ok(vec![rootfs]),
            Ok(_) => Ok(Vec::new()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(error) => Err(VmError::Io(error)),
        }
    }

    fn create_vm(&self, opts: &VmCreateOptions) -> Result<VmId, VmError> {
        if !cfg!(target_os = "windows") {
            return Err(VmError::NotAvailable("wsl: not on a Windows host"));
        }
        let name = opts.name.unwrap_or("ah-vm-wsl").to_string();
        if self.list_distros().iter().any(|d| d == &name) {
            return Err(VmError::AlreadyExists(name));
        }
        // For WSL, "create" IS "import + register". The tarball comes from
        // either the provided `image` or the configured default.
        if !opts.image.is_empty() {
            self.set_rootfs_tarball_path(opts.image);
        }
        self.import_distro(&name)?;
        Ok(name)
    }

    fn start_vm(&self, _vm: &VmId) -> Result<(), VmError> {
        // WSL distros are "started" implicitly on the next exec. No-op.
        Ok(())
    }

    fn stop_vm(&self, vm: &VmId, _force: bool) -> Result<(), VmError> {
        self.terminate_distro(vm);
        Ok(())
    }

    fn delete_vm(&self, vm: &VmId, _force: bool) -> Result<(), VmError> {
        self.terminate_distro(vm);
        self.unregister_distro(vm);
        if let Ok(mut active) = self.active_distros.lock() {
            if let Some(dir) = active.remove(vm) {
                let _ = std::fs::remove_dir_all(&dir);
            }
        }
        Ok(())
    }

    fn get_vm(&self, vm: &VmId) -> Result<VmInfo, VmError> {
        if !self.list_distros().iter().any(|d| d == vm) {
            return Err(VmError::NotFound(vm.clone()));
        }
        // WSL doesn't surface per-distro state cleanly enough to map to
        // Running/Stopped reliably; treat all listed distros as running for
        // the purposes of this snapshot.
        Ok(VmInfo {
            id: vm.clone(),
            name: vm.clone(),
            state: VmState::Running,
            arch: Some("x86_64".to_string()),
            os: Some("linux".to_string()),
            ssh_endpoint: None,
        })
    }

    fn list_vms(&self) -> Result<Vec<VmInfo>, VmError> {
        let mut out = Vec::new();
        for d in self.list_distros() {
            if let Ok(info) = self.get_vm(&d) {
                out.push(info);
            }
        }
        Ok(out)
    }

    fn exec(&self, vm: &VmId, cmd: &[&str], opts: &ExecOptions) -> Result<ExecResult, VmError> {
        if !cfg!(target_os = "windows") {
            return Err(VmError::NotAvailable("wsl: not on a Windows host"));
        }
        // Build `wsl -d <distro> --user <user> --exec /bin/bash -c
        // '<env-prefix> <cmd-quoted>'`.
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
        let user = opts.user.unwrap_or(self.default_user.as_str());
        let out = Command::new("wsl.exe")
            .args(["-d", vm, "--user", user, "--exec", "/bin/bash", "-c", &line])
            .reliable_output()
            .map_err(VmError::Io)?;
        Ok(ExecResult {
            exit_code: out.status.code().unwrap_or(-1),
            stdout: out.stdout,
            stderr: out.stderr,
        })
    }

    fn copy_to_vm(&self, vm: &VmId, host_path: &Path, guest_path: &str) -> Result<(), VmError> {
        if !cfg!(target_os = "windows") {
            return Err(VmError::NotAvailable("wsl: not on a Windows host"));
        }
        let mounted = host_path_to_wsl_path(host_path);
        let parent = std::path::Path::new(guest_path)
            .parent()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();
        let mkdir = if parent.is_empty() {
            String::new()
        } else {
            format!("mkdir -p \"{parent}\" && ")
        };
        let cmd = format!("{mkdir}cp -a \"{mounted}\" \"{guest_path}\"");
        let out = Command::new("wsl.exe")
            .args(["-d", vm, "--exec", "/bin/sh", "-c", &cmd])
            .reliable_output()
            .map_err(VmError::Io)?;
        if out.status.success() {
            Ok(())
        } else {
            Err(VmError::OperationFailed(format!(
                "wsl in-distro cp failed: {}",
                String::from_utf8_lossy(&out.stdout)
            )))
        }
    }

    fn copy_from_vm(&self, vm: &VmId, guest_path: &str, host_path: &Path) -> Result<(), VmError> {
        if !cfg!(target_os = "windows") {
            return Err(VmError::NotAvailable("wsl: not on a Windows host"));
        }
        if let Some(parent) = host_path.parent() {
            if !parent.as_os_str().is_empty() {
                let _ = std::fs::create_dir_all(parent);
            }
        }
        let mounted = host_path_to_wsl_path(host_path);
        let mounted_parent = std::path::Path::new(&mounted)
            .parent()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();
        let mkdir = if mounted_parent.is_empty() {
            String::new()
        } else {
            format!("mkdir -p \"{mounted_parent}\" && ")
        };
        let cmd = format!("{mkdir}cp -a \"{guest_path}\" \"{mounted}\"");
        let out = Command::new("wsl.exe")
            .args(["-d", vm, "--exec", "/bin/sh", "-c", &cmd])
            .reliable_output()
            .map_err(VmError::Io)?;
        if out.status.success() {
            Ok(())
        } else {
            Err(VmError::OperationFailed(format!(
                "wsl in-distro cp failed: {}",
                String::from_utf8_lossy(&out.stdout)
            )))
        }
    }

    fn ssh_endpoint(&self, _vm: &VmId) -> Result<SshEndpoint, VmError> {
        // WSL doesn't use SSH transport — exec goes through `wsl --exec`.
        Err(VmError::NotAvailable(
            "wsl: no SSH endpoint (transport is wsl --exec)",
        ))
    }

    fn provision_baseline(&self, source_image: Option<&str>) -> Result<(), VmError> {
        if let Some(img) = source_image {
            if !img.is_empty() {
                self.set_rootfs_tarball_path(img);
            }
        }
        let tarball = self.rootfs_tarball();
        if tarball.is_empty() {
            return Err(VmError::OperationFailed(
                "WslOrchestrator: rootfs tarball path not configured".to_string(),
            ));
        }
        // On Windows we sanity-check the tarball is present.
        if cfg!(target_os = "windows") && !Path::new(&tarball).exists() {
            return Err(VmError::OperationFailed(format!(
                "WslOrchestrator: rootfs tarball missing at {tarball}; download it via \
                 the reprobuild WSL runner or pass source_image=<path>"
            )));
        }
        Ok(())
    }

    fn revert_to_baseline(
        &self,
        _baseline_name: &str,
        create_opts: &VmCreateOptions,
    ) -> Result<VmId, VmError> {
        let name = if let Some(n) = create_opts.name {
            n.to_string()
        } else {
            format!(
                "{}-{}",
                self.distro_prefix,
                SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
            )
        };
        // Wipe any stale distro with the same name.
        if self.list_distros().iter().any(|d| d == &name) {
            self.terminate_distro(&name);
            self.unregister_distro(&name);
        }
        if !create_opts.image.is_empty() {
            self.set_rootfs_tarball_path(create_opts.image);
        }
        self.import_distro(&name)?;
        Ok(name)
    }

    // -----------------------------------------------------------------------
    // M30: Snapshot/Restore parity
    //
    // WSL has no native snapshot mechanism, but `wsl --export <distro>
    // <file.tar>` produces a complete rootfs tarball that can be replayed via
    // `wsl --import`. We use that pair as the snapshot/restore primitive.
    // Tarballs are stored under `<install-root>\snapshots\<distro>\<name>.tar`.
    // -----------------------------------------------------------------------

    fn snapshot(&self, vm: &VmId, name: &str) -> Result<String, VmError> {
        if !cfg!(target_os = "windows") {
            return Err(VmError::NotAvailable("wsl: not on a Windows host"));
        }
        if !self.list_distros().iter().any(|d| d == vm) {
            return Err(VmError::NotFound(vm.clone()));
        }
        let snap_dir = wsl_snapshot_dir(&self.install_root(), vm);
        std::fs::create_dir_all(&snap_dir).map_err(VmError::Io)?;
        let snap_path = snap_dir.join(format!("{name}.tar"));
        if snap_path.exists() {
            return Err(VmError::AlreadyExists(name.to_string()));
        }
        // Terminate first to ensure a consistent on-disk image.
        self.terminate_distro(vm);
        let out = Command::new("wsl.exe")
            .args(["--export", vm, &snap_path.to_string_lossy()])
            .reliable_output()
            .map_err(VmError::Io)?;
        if !out.status.success() {
            let _ = std::fs::remove_file(&snap_path);
            return Err(VmError::OperationFailed(format!(
                "wsl --export {vm} failed: {}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )));
        }
        Ok(name.to_string())
    }

    fn restore_snapshot(&self, vm: &VmId, snapshot: &str) -> Result<(), VmError> {
        if !cfg!(target_os = "windows") {
            return Err(VmError::NotAvailable("wsl: not on a Windows host"));
        }
        let snap_dir = wsl_snapshot_dir(&self.install_root(), vm);
        let snap_path = snap_dir.join(format!("{snapshot}.tar"));
        if !snap_path.exists() {
            return Err(VmError::NotFound(format!(
                "snapshot '{snapshot}' not found for VM '{vm}'"
            )));
        }
        // Wipe the existing distro and re-import from the snap tarball.
        self.terminate_distro(vm);
        self.unregister_distro(vm);
        let install_dir = format!("{}\\{}", self.install_root(), vm);
        std::fs::create_dir_all(&install_dir).map_err(VmError::Io)?;
        let out = Command::new("wsl.exe")
            .args([
                "--import",
                vm,
                &install_dir,
                &snap_path.to_string_lossy(),
                "--version",
                "2",
            ])
            .reliable_output()
            .map_err(VmError::Io)?;
        if out.status.success() {
            if let Ok(mut active) = self.active_distros.lock() {
                active.insert(vm.clone(), install_dir);
            }
            Ok(())
        } else {
            Err(VmError::OperationFailed(format!(
                "wsl --import {vm} from snapshot {snapshot} failed: {}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )))
        }
    }

    fn list_snapshots(&self, vm: &VmId) -> Result<Vec<String>, VmError> {
        let snap_dir = wsl_snapshot_dir(&self.install_root(), vm);
        if !snap_dir.exists() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for entry in std::fs::read_dir(&snap_dir).map_err(VmError::Io)? {
            let entry = entry.map_err(VmError::Io)?;
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) == Some("tar") {
                if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                    out.push(stem.to_string());
                }
            }
        }
        out.sort();
        Ok(out)
    }
}

fn wsl_snapshot_dir(install_root: &str, distro: &str) -> PathBuf {
    PathBuf::from(install_root).join("snapshots").join(distro)
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Parse the UTF-16-LE-ish output of `wsl --list --quiet`.
///
/// `wsl.exe` historically emits its output as UTF-16-LE with stray nulls.
/// We strip null bytes, decode as UTF-8 best-effort, and split on newlines.
pub fn parse_wsl_list_quiet(raw: &[u8]) -> Vec<String> {
    let mut cleaned: Vec<u8> = Vec::with_capacity(raw.len());
    for &b in raw {
        if b != 0 {
            cleaned.push(b);
        }
    }
    let text = String::from_utf8_lossy(&cleaned);
    let mut out = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim().trim_end_matches('\r');
        if !trimmed.is_empty() {
            out.push(trimmed.to_string());
        }
    }
    out
}

/// Translate a Windows host path to its WSL `/mnt/<drive>/...` equivalent.
///
/// Example: `D:\foo\bar` → `/mnt/d/foo/bar`. On non-Windows hosts (where
/// this code path is only reached by tests) the input is returned mostly
/// unchanged.
pub fn host_path_to_wsl_path(p: &Path) -> String {
    let s = p.to_string_lossy().to_string();
    let bytes = s.as_bytes();
    if bytes.len() >= 3 && bytes[1] == b':' && (bytes[2] == b'\\' || bytes[2] == b'/') {
        let drive = (bytes[0] as char).to_ascii_lowercase();
        let rest: String = s[2..].chars().map(|c| if c == '\\' { '/' } else { c }).collect();
        format!("/mnt/{drive}{rest}")
    } else {
        s.replace('\\', "/")
    }
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn wsl_image_inventory_and_probe_propagate_path_errors() {
        use std::io::Write as _;

        let temp = tempfile::tempdir().expect("create WSL inventory fixture");
        let invalid_parent = temp.path().join("not-a-directory");
        std::fs::write(&invalid_parent, b"file").expect("create invalid WSL path parent");
        let invalid_rootfs = invalid_parent.join("rootfs.tar.gz");
        let orch = WslOrchestrator::new();
        orch.set_rootfs_tarball_path(&invalid_rootfs.to_string_lossy());

        let inventory_error = orch
            .list_images()
            .expect_err("failed WSL inventory must not become an empty list");
        let probe_error = orch
            .image_exists(invalid_rootfs.to_string_lossy().as_ref())
            .expect_err("failed WSL probe must not become authoritative absence");
        let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("target/test-logs/ah-vm-wsl");
        std::fs::create_dir_all(&log_dir).expect("create WSL test log directory");
        let log_path = log_dir.join(format!(
            "wsl-image-inventory-fails-closed-{}-{}.log",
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
            .expect("create unique WSL test log");
        writeln!(
            log,
            "inventory_error={inventory_error:#}\nprobe_error={probe_error:#}"
        )
        .expect("write WSL test log");
        let log_size = log.metadata().map(|metadata| metadata.len()).unwrap_or(0);
        assert!(
            matches!(inventory_error, VmError::Io(_)) && matches!(probe_error, VmError::Io(_)),
            "WSL inventory uncertainty must remain an I/O error; log={} ({log_size} bytes)",
            log_path.display()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_wsl_list_quiet_strips_nulls() {
        let raw = b"U\0b\0u\0n\0t\0u\0\n\0r\0e\0p\0r\0o\0-\0a\0\n\0";
        let names = parse_wsl_list_quiet(raw);
        assert_eq!(names, vec!["Ubuntu", "repro-a"]);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_wsl_list_quiet_empty() {
        assert!(parse_wsl_list_quiet(b"").is_empty());
        assert!(parse_wsl_list_quiet(b"\n\n").is_empty());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_host_path_to_wsl_path_drive() {
        assert_eq!(
            host_path_to_wsl_path(Path::new("D:\\metacraft\\repo")),
            "/mnt/d/metacraft/repo"
        );
        assert_eq!(
            host_path_to_wsl_path(Path::new("C:/foo/bar")),
            "/mnt/c/foo/bar"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_host_path_to_wsl_path_relative() {
        assert_eq!(host_path_to_wsl_path(Path::new("foo\\bar")), "foo/bar");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_guest_posix_script_embedded() {
        assert!(GUEST_POSIX_SCRIPT.starts_with("#!/bin/sh"));
        assert!(GUEST_POSIX_SCRIPT.contains("install-trace-shim"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_wsl_orchestrator_constructs_on_any_host() {
        // The Nim backend compiles cleanly anywhere; methods raise on a
        // non-Windows host. The Rust backend mirrors this — `new()` always
        // succeeds and `is_available()` returns `false` off-Windows.
        let o = WslOrchestrator::new();
        if !cfg!(target_os = "windows") {
            assert!(!o.is_available());
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_wsl_orchestrator_is_send_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<WslOrchestrator>();
    }

    #[test]
    #[serial_test::parallel(env)]
    #[cfg(not(target_os = "windows"))]
    fn test_wsl_methods_return_not_available_off_windows() {
        let o = WslOrchestrator::new();
        let create_opts = VmCreateOptions {
            name: Some("foo"),
            image: "tarball.tar.gz",
            cpus: None,
            memory_mb: None,
            disk_gb: None,
            mounts: Vec::new(),
            ssh_user: None,
            cloud_init: None,
        };
        assert!(matches!(
            o.create_vm(&create_opts),
            Err(VmError::NotAvailable(_))
        ));
        assert!(matches!(
            o.exec(&"foo".to_string(), &["true"], &ExecOptions::default()),
            Err(VmError::NotAvailable(_))
        ));
    }

    /// M30: verify the snapshot dir layout is rooted under the install root.
    #[test]
    #[serial_test::parallel(env)]
    fn test_wsl_snapshot_dir_layout() {
        let d = wsl_snapshot_dir("D:\\metacraft\\wsl-m69-posix-state", "ah-vm-wsl-123");
        let s = d.to_string_lossy().replace('/', "\\");
        assert!(s.contains("snapshots"));
        assert!(s.contains("ah-vm-wsl-123"));
    }

    /// M30: off-Windows the snapshot/restore methods short-circuit to
    /// NotAvailable rather than attempting wsl.exe.
    #[test]
    #[serial_test::parallel(env)]
    #[cfg(not(target_os = "windows"))]
    fn test_wsl_snapshot_off_windows_not_available() {
        let o = WslOrchestrator::new();
        assert!(matches!(
            o.snapshot(&"foo".to_string(), "clean"),
            Err(VmError::NotAvailable(_))
        ));
        assert!(matches!(
            o.restore_snapshot(&"foo".to_string(), "clean"),
            Err(VmError::NotAvailable(_))
        ));
    }
}
