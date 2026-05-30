// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Windows-only lifecycle helper for `agentfs-winfsp-host.exe`.
//!
//! On Windows AgentFS does not have a privileged daemon equivalent —
//! instead a per-user WinFsp host process is responsible for keeping the
//! mount alive. This helper:
//!
//!   * locates the host binary under `target/release` (preferred) or
//!     `target/debug` (dev fallback);
//!   * spawns it at the canonical default mount point
//!     ([`ah_domain_types::get_default_mount_point`]) so callers that
//!     probe the default `.agentfs\control` path find it;
//!   * waits up to a configurable deadline for the control file to
//!     appear before declaring the mount ready;
//!   * holds the child handle behind a `Drop` guard that terminates the
//!     process when the helper is dropped — used in Phase 1 as a
//!     `OnceLock` process-singleton inside `agentfs.rs`, and in Phase 2
//!     by `ah daemon serve`'s Windows path.
//!
//! Per Auto-Daemonization.md, ownership of this lifecycle eventually
//! moves to the unified `ah daemon serve` process; the helper itself
//! does not depend on that and is reusable from either site.

#![cfg(target_os = "windows")]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

/// Default deadline before declaring the WinFsp mount unready.  The
/// underlying FspFileSystemStartDispatcher returns before the kernel
/// mount is fully visible, so we have to poll.  60 s matches
/// `scripts/start-agentfs-winfsp-host-ci.ps1`'s `$ReadyTimeoutSeconds`.
pub const DEFAULT_READY_TIMEOUT: Duration = Duration::from_secs(60);

/// Drop-guarded handle to a running `agentfs-winfsp-host.exe`.  Killing
/// the child on drop releases the WinFsp mount; the operating system
/// then reclaims the mount point.
pub struct WinFspHost {
    child: Option<Child>,
    mount_point: PathBuf,
}

impl WinFspHost {
    /// Spawn the host at the canonical default mount point and wait for
    /// `<mount_point>\.agentfs\control` to appear.
    pub fn start_at_default() -> Result<Self> {
        let mount_point = ah_domain_types::get_default_mount_point();
        Self::start(&mount_point, DEFAULT_READY_TIMEOUT)
    }

    /// Spawn the host at a specific mount point with a configurable
    /// ready deadline.  The mount point must be either a drive letter
    /// (`"Z:"`) or an empty directory on an NTFS volume — WinFsp's
    /// `FspFileSystemSetMountPoint` rejects non-empty directories.
    pub fn start(mount_point: &Path, ready_timeout: Duration) -> Result<Self> {
        let host_exe = locate_host_binary().context("locating agentfs-winfsp-host.exe")?;
        prepare_mount_point(mount_point)
            .with_context(|| format!("preparing mount point {}", mount_point.display()))?;

        let winfsp_bin = locate_winfsp_bin_dir()?;

        let mount_arg = mount_point_argument(mount_point);
        let mut cmd = Command::new(&host_exe);
        cmd.arg(&mount_arg);
        // WinFsp's user-mode host load-time-links `winfsp-x64.dll` from
        // its installed `bin\` directory via the standard DLL search
        // order. Inherit our PATH but prepend the WinFsp bin dir so the
        // child does not depend on the caller having sourced env.ps1.
        prepend_winfsp_bin_to_path(&mut cmd, &winfsp_bin);
        // Capture host stderr to a known log file so startup failures
        // can be diagnosed without the user re-running under a wrapper.
        // The log lives next to the host binary so a single workspace
        // has one canonical "what did the host say last time" record.
        let log_path = host_log_path(&host_exe);
        let stderr_file = std::fs::File::create(&log_path)
            .with_context(|| format!("creating WinFsp host log at {}", log_path.display()))?;
        cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::from(stderr_file));

        // The host is meant to outlive its immediate caller (the `ah`
        // invocation that auto-spawned it) and become a long-lived
        // per-user background process — see Auto-Daemonization.md.
        // Detach from the parent's console and process group so it
        // doesn't pick up Ctrl+C delivered to whatever shell ran `ah`,
        // and so its lifetime isn't tied to the parent's console.
        // Matches the flag pair used by `ah-daemon::spawn::spawn_detached`
        // for the same reason.
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        cmd.creation_flags(CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS);

        let child = cmd.spawn().with_context(|| format!("spawning {}", host_exe.display()))?;

        wait_for_control_file(mount_point, ready_timeout, child.id()).map_err(|e| {
            // Best-effort cleanup if the mount never came up.
            let _ = kill_child_silent(child.id());
            // Surface the host's stderr tail so the caller has
            // something actionable.
            let tail = std::fs::read_to_string(&log_path).unwrap_or_default();
            let tail = tail.lines().rev().take(20).collect::<Vec<_>>();
            let mut tail = tail;
            tail.reverse();
            anyhow::anyhow!(
                "{e}\nagentfs-winfsp-host stderr (tail) — full log: {}\n{}",
                log_path.display(),
                tail.join("\n")
            )
        })?;

        tracing::info!(
            mount = %mount_point.display(),
            host_exe = %host_exe.display(),
            "AgentFS WinFsp host ready"
        );

        Ok(Self {
            child: Some(child),
            mount_point: mount_point.to_path_buf(),
        })
    }

    /// Mount point this host was spawned at.
    pub fn mount_point(&self) -> &Path {
        &self.mount_point
    }

    /// Resolved control file path (`<mount_point>\.agentfs\control`).
    pub fn control_path(&self) -> PathBuf {
        self.mount_point.join(".agentfs").join("control")
    }
}

impl Drop for WinFspHost {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            // SIGTERM-equivalent on Windows is just `TerminateProcess`
            // via `Child::kill`. The host's Drop unmounts via WinFsp.
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn host_log_path(host_exe: &Path) -> PathBuf {
    host_exe
        .parent()
        .map(|p| p.join("agentfs-winfsp-host.log"))
        .unwrap_or_else(|| PathBuf::from("agentfs-winfsp-host.log"))
}

fn locate_host_binary() -> Result<PathBuf> {
    // Resolve relative to the workspace's `target/` directory.  We
    // accept either the release or debug variant; release is preferred
    // because that's what `just bench-nim` and CI build.
    let workspace_root = detect_workspace_root()?;
    let candidates = [
        workspace_root.join("target").join("release").join("agentfs-winfsp-host.exe"),
        workspace_root.join("target").join("debug").join("agentfs-winfsp-host.exe"),
    ];
    for candidate in &candidates {
        if candidate.exists() {
            return Ok(candidate.clone());
        }
    }
    bail!(
        "agentfs-winfsp-host.exe not found under {}/target/{{release,debug}}/. \
         Build it with: cargo build --release -p agentfs-winfsp-host",
        workspace_root.display()
    )
}

fn detect_workspace_root() -> Result<PathBuf> {
    // The host helper is invoked from inside the workspace (CLI, daemon,
    // bench).  Walk up from the current exe to find a Cargo.lock; that's
    // the workspace root.
    let exe = std::env::current_exe().context("std::env::current_exe")?;
    for ancestor in exe.ancestors() {
        if ancestor.join("Cargo.lock").is_file() {
            return Ok(ancestor.to_path_buf());
        }
    }
    // Fallback: current directory.  Bench invocations always cd into
    // the workspace before invoking `ah`.
    std::env::current_dir().context("std::env::current_dir")
}

fn locate_winfsp_bin_dir() -> Result<PathBuf> {
    // WinFsp's MSI installs to `%ProgramFiles(x86)%\WinFsp` on x64 and
    // `%ProgramFiles%\WinFsp` on ARM64.  Mirror the lookup in
    // scripts/start-agentfs-winfsp-host-ci.ps1.
    let pf_x86 = std::env::var_os("ProgramFiles(x86)").map(PathBuf::from);
    let pf = std::env::var_os("ProgramFiles").map(PathBuf::from);
    for base in [pf_x86, pf].into_iter().flatten() {
        let candidate = base.join("WinFsp").join("bin");
        if candidate.is_dir() {
            return Ok(candidate);
        }
    }
    bail!(
        "WinFsp installation not found under Program Files\\WinFsp\\bin. \
         Re-run scripts/windows-devenv/windows-diy-sync.ps1 to install it."
    )
}

fn prepend_winfsp_bin_to_path(cmd: &mut Command, winfsp_bin: &Path) {
    let separator = ";";
    let existing = std::env::var_os("PATH").unwrap_or_default();
    let mut new_path = std::ffi::OsString::new();
    new_path.push(winfsp_bin);
    if !existing.is_empty() {
        new_path.push(separator);
        new_path.push(&existing);
    }
    cmd.env("PATH", new_path);
}

fn mount_point_argument(mount_point: &Path) -> std::ffi::OsString {
    // The host CLI accepts either a drive letter ("Z:") or an
    // absolute NTFS directory path.  Pass it through unmodified — the
    // CLI itself does no parsing beyond `clap`'s string capture.
    mount_point.as_os_str().to_os_string()
}

fn prepare_mount_point(mount_point: &Path) -> Result<()> {
    // Drive-letter mount: nothing to prepare.
    if is_drive_letter(mount_point) {
        if mount_point.exists() {
            bail!(
                "drive {} is already in use; pick another letter or unmount the existing volume",
                mount_point.display()
            );
        }
        return Ok(());
    }
    // Directory mount: only the parent must exist; WinFsp itself
    // creates the mount-point leaf during FspFileSystemSetMountPoint
    // and bails with STATUS_OBJECT_NAME_COLLISION (NTSTATUS
    // 0xD0000035) if the directory already exists, even when empty.
    // Pre-create only the parent and let WinFsp own the leaf.  If the
    // leaf already exists from a prior crash and is empty, remove it
    // so this run can take it over cleanly; if non-empty, bail loudly.
    let parent = mount_point
        .parent()
        .ok_or_else(|| anyhow::anyhow!("mount point {} has no parent", mount_point.display()))?;
    std::fs::create_dir_all(parent)
        .with_context(|| format!("creating parent {}", parent.display()))?;
    match std::fs::read_dir(mount_point) {
        Ok(mut it) => {
            if it.next().is_some() {
                bail!(
                    "mount point directory {} is not empty; refuse to overwrite",
                    mount_point.display()
                );
            }
            // Empty leftover dir from a prior unclean shutdown — remove
            // it so WinFsp can claim the path.
            std::fs::remove_dir(mount_point).with_context(|| {
                format!(
                    "removing stale empty mount-point dir {}",
                    mount_point.display()
                )
            })?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => { /* expected */ }
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

fn is_drive_letter(path: &Path) -> bool {
    let s = path.to_string_lossy();
    let bytes = s.as_bytes();
    matches!(bytes, [c, b':'] | [c, b':', b'\\'] | [c, b':', b'/'] if c.is_ascii_alphabetic())
}

fn wait_for_control_file(mount_point: &Path, timeout: Duration, child_pid: u32) -> Result<()> {
    let control_path = mount_point.join(".agentfs").join("control");
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if control_path.exists() {
            return Ok(());
        }
        if !is_pid_alive(child_pid) {
            bail!(
                "agentfs-winfsp-host (pid {}) exited before the control file appeared at {}",
                child_pid,
                control_path.display()
            );
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    bail!(
        "AgentFS WinFsp mount did not become ready within {:?}: control file {} did not appear",
        timeout,
        control_path.display()
    )
}

fn is_pid_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    const STILL_ACTIVE: u32 = 259;
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return false;
        }
        let mut exit_code: u32 = 0;
        let ok = GetExitCodeProcess(handle, &mut exit_code);
        CloseHandle(handle);
        ok != 0 && exit_code == STILL_ACTIVE
    }
}

fn kill_child_silent(pid: u32) -> Result<()> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};
    unsafe {
        let handle = OpenProcess(PROCESS_TERMINATE, 0, pid);
        if handle.is_null() {
            bail!("OpenProcess({}, PROCESS_TERMINATE) failed", pid);
        }
        let _ = TerminateProcess(handle, 1);
        CloseHandle(handle);
    }
    Ok(())
}
