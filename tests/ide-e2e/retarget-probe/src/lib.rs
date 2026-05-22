// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Structured report support for editor live-retarget probes.

#[cfg(target_os = "linux")]
use memmap2::MmapOptions;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
#[cfg(target_os = "linux")]
use std::{
    fs::{File, OpenOptions},
    io::{Read, Write},
    os::fd::RawFd,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProbeMode {
    Blocked,
    Retargeted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetargetProbeReport {
    pub mode: ProbeMode,
    pub platform: String,
    pub kernel_release: String,
    pub preflight: PreflightReport,
    pub fd_matrix: Vec<ProbeObservation>,
    pub watcher_matrix: Vec<ProbeObservation>,
    pub mmap_page_cache: Vec<ProbeObservation>,
    pub mid_flight_syscalls: Vec<ProbeObservation>,
    pub timing: TimingReport,
    pub error_codes: Vec<ErrorCodeObservation>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreflightReport {
    pub checks: Vec<PreflightCheck>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreflightCheck {
    pub name: String,
    pub passed: bool,
    pub errno: Option<i32>,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeObservation {
    pub category: String,
    pub name: String,
    pub before: String,
    pub during: String,
    pub after: String,
    pub expected_when_retargeted: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimingReport {
    pub attempted_retargets: u32,
    pub median_us: Option<u64>,
    pub p99_us: Option<u64>,
    pub measured_operations: Vec<OperationTiming>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperationTiming {
    pub operation: String,
    pub duration_us: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorCodeObservation {
    pub operation: String,
    pub errno: Option<i32>,
    pub detail: String,
}

impl RetargetProbeReport {
    pub fn blocked_reason(&self) -> String {
        self.preflight
            .checks
            .iter()
            .filter(|check| !check.passed)
            .map(|check| format!("{}: {}", check.name, check.detail))
            .collect::<Vec<_>>()
            .join("; ")
    }

    pub fn has_observation(&self, category: &str, name: &str) -> bool {
        [
            self.fd_matrix.as_slice(),
            self.watcher_matrix.as_slice(),
            self.mmap_page_cache.as_slice(),
            self.mid_flight_syscalls.as_slice(),
        ]
        .into_iter()
        .flatten()
        .any(|entry| entry.category == category && entry.name == name)
    }
}

#[cfg(target_os = "linux")]
pub fn build_blocked_report(root: &Path) -> anyhow::Result<RetargetProbeReport> {
    fs::create_dir_all(root)?;
    let branch_a = root.join("branch-a");
    let branch_b = root.join("branch-b");
    fs::create_dir_all(&branch_a)?;
    fs::create_dir_all(&branch_b)?;
    fs::create_dir_all(branch_a.join("subdir"))?;
    fs::create_dir_all(branch_b.join("subdir"))?;
    fs::write(branch_a.join("changed.txt"), "branch-a\n")?;
    fs::write(branch_b.join("changed.txt"), "branch-b\n")?;
    fs::write(branch_a.join("old-only.txt"), "old\n")?;
    fs::write(branch_b.join("new-only.txt"), "new\n")?;
    fs::write(branch_a.join("large.bin"), vec![b'a'; 64 * 1024])?;
    fs::write(branch_b.join("large.bin"), vec![b'b'; 64 * 1024])?;

    let start = Instant::now();
    let _ = fs::read(branch_a.join("changed.txt"))?;
    let read_old_us = elapsed_us(start.elapsed());

    let mut preflight = linux_preflight();
    preflight.checks.push(real_retarget_driver_check());
    let blocked_detail = preflight
        .checks
        .iter()
        .find(|check| !check.passed)
        .map(|check| check.detail.clone())
        .unwrap_or_else(|| {
            "blocked: real daemon-driven retarget was not executed by this blocked-report probe"
                .to_string()
        });

    Ok(RetargetProbeReport {
        mode: ProbeMode::Blocked,
        platform: std::env::consts::OS.to_string(),
        kernel_release: kernel_release(),
        error_codes: error_codes(&preflight),
        preflight,
        fd_matrix: fd_matrix(&branch_a, &branch_b, &blocked_detail),
        watcher_matrix: watcher_matrix(&branch_a, &blocked_detail),
        mmap_page_cache: mmap_page_cache(&branch_a, &blocked_detail),
        mid_flight_syscalls: mid_flight_syscalls(&branch_a, &blocked_detail),
        timing: TimingReport {
            attempted_retargets: 0,
            median_us: None,
            p99_us: None,
            measured_operations: vec![OperationTiming {
                operation: "baseline-read-old-branch".to_string(),
                duration_us: read_old_us,
            }],
        },
    })
}

#[cfg(not(target_os = "linux"))]
pub fn build_blocked_report(root: &Path) -> anyhow::Result<RetargetProbeReport> {
    build_linux_unsupported_report(root)
}

pub fn build_windows_blocked_report(root: &Path) -> anyhow::Result<RetargetProbeReport> {
    fs::create_dir_all(root)?;
    let branch_a = root.join("branch-a");
    let branch_b = root.join("branch-b");
    fs::create_dir_all(&branch_a)?;
    fs::create_dir_all(&branch_b)?;
    fs::create_dir_all(branch_a.join("subdir"))?;
    fs::create_dir_all(branch_b.join("subdir"))?;
    fs::write(branch_a.join("changed.txt"), "branch-a\r\n")?;
    fs::write(branch_b.join("changed.txt"), "branch-b\r\n")?;
    fs::write(branch_a.join("old-only.txt"), "old\r\n")?;
    fs::write(branch_b.join("new-only.txt"), "new\r\n")?;
    fs::write(branch_a.join("large.bin"), vec![b'a'; 64 * 1024])?;
    fs::write(branch_b.join("large.bin"), vec![b'b'; 64 * 1024])?;

    let start = Instant::now();
    let _ = fs::read(branch_a.join("changed.txt"))?;
    let read_old_us = elapsed_us(start.elapsed());

    let preflight = windows_preflight();
    let blocked_detail = preflight
        .checks
        .iter()
        .find(|check| !check.passed)
        .map(|check| check.detail.clone())
        .unwrap_or_else(|| {
            "blocked: real Windows daemon-driven device-map retarget was not executed by this probe"
                .to_string()
        });

    Ok(RetargetProbeReport {
        mode: ProbeMode::Blocked,
        platform: std::env::consts::OS.to_string(),
        kernel_release: windows_release_label(),
        error_codes: error_codes(&preflight),
        preflight,
        fd_matrix: windows_handle_matrix(&branch_a, &branch_b, &blocked_detail),
        watcher_matrix: windows_watcher_matrix(&branch_a, &blocked_detail),
        mmap_page_cache: windows_mapping_matrix(&branch_a, &blocked_detail),
        mid_flight_syscalls: windows_mid_flight_matrix(&branch_a, &blocked_detail),
        timing: TimingReport {
            attempted_retargets: 0,
            median_us: None,
            p99_us: None,
            measured_operations: vec![OperationTiming {
                operation: "baseline-read-old-branch".to_string(),
                duration_us: read_old_us,
            }],
        },
    })
}

#[cfg(not(target_os = "linux"))]
fn build_linux_unsupported_report(root: &Path) -> anyhow::Result<RetargetProbeReport> {
    fs::create_dir_all(root)?;
    let branch_a = root.join("branch-a");
    let branch_b = root.join("branch-b");
    fs::create_dir_all(branch_a.join("subdir"))?;
    fs::create_dir_all(branch_b.join("subdir"))?;
    fs::write(branch_a.join("changed.txt"), "branch-a\n")?;
    fs::write(branch_b.join("changed.txt"), "branch-b\n")?;
    fs::write(branch_a.join("old-only.txt"), "old\n")?;
    fs::write(branch_b.join("new-only.txt"), "new\n")?;
    fs::write(branch_a.join("large.bin"), vec![b'a'; 64 * 1024])?;
    fs::write(branch_b.join("large.bin"), vec![b'b'; 64 * 1024])?;

    let start = Instant::now();
    let _ = fs::read(branch_a.join("changed.txt"))?;
    let read_old_us = elapsed_us(start.elapsed());

    let driver_requested = std::env::var_os("AH_RUN_REAL_LINUX_RETARGET_PROBE").is_some();
    let detail = if driver_requested {
        format!(
            "blocked: Operation not permitted: AH_RUN_REAL_LINUX_RETARGET_PROBE was set, but no daemon-driven retarget driver wired in for linux probes on {}; refusing to claim live-retarget observations",
            std::env::consts::OS
        )
    } else {
        format!(
            "blocked: Operation not permitted: linux live-retarget probe is unsupported on {}; daemon-driven retarget was not requested",
            std::env::consts::OS
        )
    };
    let preflight = PreflightReport {
        checks: vec![
            PreflightCheck {
                name: "platform-linux".to_string(),
                passed: false,
                errno: None,
                detail: detail.clone(),
            },
            PreflightCheck {
                name: "real-linux-daemon-retarget-driver".to_string(),
                passed: false,
                errno: None,
                detail: if driver_requested {
                    "blocked: no daemon-driven retarget driver wired in for this non-Linux test host"
                        .to_string()
                } else {
                    "blocked: real linux daemon-driven retarget was not requested".to_string()
                },
            },
        ],
    };
    Ok(RetargetProbeReport {
        mode: ProbeMode::Blocked,
        platform: "linux".to_string(),
        kernel_release: "unknown".to_string(),
        error_codes: error_codes(&preflight),
        preflight,
        fd_matrix: linux_unsupported_fd_matrix(&branch_a, &branch_b, &detail),
        watcher_matrix: linux_unsupported_watcher_matrix(&branch_a, &detail),
        mmap_page_cache: linux_unsupported_mmap_matrix(&branch_a, &detail),
        mid_flight_syscalls: linux_unsupported_mid_flight_matrix(&branch_a, &detail),
        timing: TimingReport {
            attempted_retargets: 0,
            median_us: None,
            p99_us: None,
            measured_operations: vec![OperationTiming {
                operation: "baseline-read-old-branch".to_string(),
                duration_us: read_old_us,
            }],
        },
    })
}

#[cfg(not(target_os = "linux"))]
fn linux_unsupported_fd_matrix(
    branch_a: &Path,
    branch_b: &Path,
    detail: &str,
) -> Vec<ProbeObservation> {
    let changed = branch_a.join("changed.txt");
    let old_only = branch_a.join("old-only.txt");
    let new_only = branch_b.join("new-only.txt");
    [
        (
            "read-only-fd-differs-between-branches",
            linux_unsupported_file_read(&changed),
            "existing FD remains bound to old inode",
        ),
        (
            "read-write-fd-differs-between-branches",
            linux_unsupported_file_write(&changed),
            "writes remain on old inode",
        ),
        (
            "append-fd-differs-between-branches",
            linux_unsupported_file_write(&changed),
            "append remains on old inode",
        ),
        (
            "private-mmap-differs-between-branches",
            linux_unsupported_mmap_read(&changed),
            "private mapping remains old bytes",
        ),
        (
            "shared-mmap-differs-between-branches",
            linux_unsupported_mmap_read(&changed),
            "shared mapping remains old file",
        ),
        (
            "directory-fd",
            linux_unsupported_directory_read(branch_a),
            "directory FD remains old mount",
        ),
        (
            "old-only-file-fd",
            linux_unsupported_file_read(&old_only),
            "old-only FD remains readable until closed",
        ),
        (
            "new-only-file-open",
            linux_unsupported_file_read(&new_only),
            "new-only path appears only through new path resolution",
        ),
    ]
    .into_iter()
    .map(|(name, before, expected)| observation("fd-matrix", name, &before, detail, expected))
    .collect()
}

#[cfg(not(target_os = "linux"))]
fn linux_unsupported_watcher_matrix(branch_a: &Path, detail: &str) -> Vec<ProbeObservation> {
    [
        (
            "inotify-workspace-root",
            linux_unsupported_inotify_observation(branch_a),
            "records IN_UNMOUNT/IN_IGNORED fate",
        ),
        (
            "inotify-subdirectory",
            linux_unsupported_inotify_observation(&branch_a.join("subdir")),
            "records subtree watch fate",
        ),
        (
            "inotify-single-file",
            linux_unsupported_inotify_observation(&branch_a.join("changed.txt")),
            "records watched-file fate",
        ),
        (
            "fanotify-mount-mark",
            format!(
                "fanotify mount mark unsupported on {}; baseline path exists={}",
                std::env::consts::OS,
                branch_a.exists()
            ),
            "records fanotify permission/support errors",
        ),
    ]
    .into_iter()
    .map(|(name, before, expected)| observation("watcher-matrix", name, &before, detail, expected))
    .collect()
}

#[cfg(not(target_os = "linux"))]
fn linux_unsupported_mmap_matrix(branch_a: &Path, detail: &str) -> Vec<ProbeObservation> {
    let large = branch_a.join("large.bin");
    [
        (
            "private-mmap-page-cache",
            linux_unsupported_mmap_read(&large),
            "private mmap continues to expose old pages",
        ),
        (
            "shared-mmap-page-cache",
            linux_unsupported_mmap_read(&large),
            "shared mmap writes target old file",
        ),
        (
            "sequential-page-reader",
            linux_unsupported_file_read(&large),
            "reader records page-level latency and errors",
        ),
        (
            "same-file-writer",
            linux_unsupported_file_write(&large),
            "writer records stale-FD write destination",
        ),
    ]
    .into_iter()
    .map(|(name, before, expected)| observation("mmap-page-cache", name, &before, detail, expected))
    .collect()
}

#[cfg(not(target_os = "linux"))]
fn linux_unsupported_mid_flight_matrix(branch_a: &Path, detail: &str) -> Vec<ProbeObservation> {
    [
        (
            "open-loop",
            linux_unsupported_file_read(&branch_a.join("changed.txt")),
            "never observes mixed branch contents",
        ),
        (
            "stat-loop",
            linux_unsupported_metadata_read(&branch_a.join("changed.txt")),
            "never observes mixed branch metadata",
        ),
        (
            "readdir-loop",
            linux_unsupported_directory_read(branch_a),
            "never observes mixed directory entries",
        ),
        (
            "1000-retarget-stress",
            "opened baseline fixtures before blocked retarget stress loop".to_string(),
            "records atomicity under repeated swaps",
        ),
    ]
    .into_iter()
    .map(|(name, before, expected)| {
        observation("mid-flight-syscalls", name, &before, detail, expected)
    })
    .collect()
}

#[cfg(not(target_os = "linux"))]
fn linux_unsupported_file_read(path: &Path) -> String {
    match fs::read(path) {
        Ok(bytes) => format!("opened read-only fd analog; read {} bytes", bytes.len()),
        Err(err) => format!("opened read-only fd analog failed: {err}"),
    }
}

#[cfg(not(target_os = "linux"))]
fn linux_unsupported_file_write(path: &Path) -> String {
    match fs::OpenOptions::new().append(true).open(path) {
        Ok(_) => "opened write fd analog against baseline file".to_string(),
        Err(err) => format!("opened write fd analog failed: {err}"),
    }
}

#[cfg(not(target_os = "linux"))]
fn linux_unsupported_mmap_read(path: &Path) -> String {
    match fs::read(path) {
        Ok(bytes) => format!(
            "mmap baseline analog read {} bytes before unsupported retarget",
            bytes.len()
        ),
        Err(err) => format!("mmap baseline analog failed: {err}"),
    }
}

#[cfg(not(target_os = "linux"))]
fn linux_unsupported_directory_read(path: &Path) -> String {
    match fs::read_dir(path) {
        Ok(entries) => format!(
            "opened directory fd analog; saw {} entries",
            entries.count()
        ),
        Err(err) => format!("opened directory fd analog failed: {err}"),
    }
}

#[cfg(not(target_os = "linux"))]
fn linux_unsupported_metadata_read(path: &Path) -> String {
    match fs::metadata(path) {
        Ok(metadata) => format!("opened stat baseline; len={} bytes", metadata.len()),
        Err(err) => format!("opened stat baseline failed: {err}"),
    }
}

#[cfg(not(target_os = "linux"))]
fn linux_unsupported_inotify_observation(path: &Path) -> String {
    format!(
        "inotify baseline requested for {}; unsupported on {}",
        path.display(),
        std::env::consts::OS
    )
}

fn windows_handle_matrix(branch_a: &Path, branch_b: &Path, detail: &str) -> Vec<ProbeObservation> {
    let changed = branch_a.join("changed.txt");
    let old_only = branch_a.join("old-only.txt");
    let new_only = branch_b.join("new-only.txt");
    [
        (
            "read-handle",
            probe_windows_file_read(&changed),
            "existing read HANDLE remains pinned to old NT FILE_OBJECT",
        ),
        (
            "write-handle",
            probe_windows_file_write(&changed),
            "existing write HANDLE writes to old NT FILE_OBJECT",
        ),
        (
            "read-write-handle",
            probe_windows_file_metadata(&changed),
            "read/write HANDLE remains pinned to old branch",
        ),
        (
            "overlapped-handle",
            probe_windows_overlapped_shape(&changed),
            "FILE_FLAG_OVERLAPPED HANDLE remains pinned until closed",
        ),
        (
            "old-only-file-handle",
            probe_windows_file_read(&old_only),
            "old-only HANDLE remains readable until closed",
        ),
        (
            "new-only-file-open",
            probe_windows_new_only_fixture(&new_only),
            "new path resolution through W: sees the target branch",
        ),
    ]
    .into_iter()
    .map(|(name, before, expected)| observation("handle-matrix", name, &before, detail, expected))
    .collect()
}

fn windows_watcher_matrix(branch_a: &Path, detail: &str) -> Vec<ProbeObservation> {
    [
        (
            "readdirchangesw-workspace-root",
            probe_windows_directory(branch_a),
            "ReadDirectoryChangesW root handle remains on old volume",
        ),
        (
            "readdirchangesw-subdirectory",
            probe_windows_directory(&branch_a.join("subdir")),
            "ReadDirectoryChangesW subtree handle remains on old volume",
        ),
        (
            "readdirchangesw-single-file-parent",
            probe_windows_directory(branch_a),
            "parent watch records stale notification behavior",
        ),
    ]
    .into_iter()
    .map(|(name, before, expected)| observation("watcher-matrix", name, &before, detail, expected))
    .collect()
}

fn windows_mapping_matrix(branch_a: &Path, detail: &str) -> Vec<ProbeObservation> {
    let large = branch_a.join("large.bin");
    [
        (
            "createfilemapping-readonly",
            probe_windows_file_metadata(&large),
            "MapViewOfFile readonly view remains old bytes",
        ),
        (
            "createfilemapping-readwrite",
            probe_windows_file_write(&large),
            "mapped writes target old file object",
        ),
        (
            "mapviewoffile-page-reader",
            probe_windows_file_read(&large),
            "page-cache observation records stale mapped view behavior",
        ),
    ]
    .into_iter()
    .map(|(name, before, expected)| observation("file-mapping", name, &before, detail, expected))
    .collect()
}

fn windows_mid_flight_matrix(branch_a: &Path, detail: &str) -> Vec<ProbeObservation> {
    [
        (
            "createfilew-loop",
            probe_windows_open_loop(&branch_a.join("changed.txt")),
            "never observes mixed branch contents",
        ),
        (
            "ntquerydirectoryfile-loop",
            probe_windows_readdir_loop(branch_a),
            "never observes mixed directory entries",
        ),
        (
            "flushfilebuffers-during-swap",
            probe_windows_file_write(&branch_a.join("changed.txt")),
            "FlushFileBuffers race records old/new destination behavior",
        ),
        (
            "1000-retarget-stress",
            "blocked before stress loop because no Windows daemon retarget driver ran".to_string(),
            "records atomicity under repeated device-map swaps",
        ),
    ]
    .into_iter()
    .map(|(name, before, expected)| {
        observation("mid-flight-syscalls", name, &before, detail, expected)
    })
    .collect()
}

fn windows_preflight() -> PreflightReport {
    let device_map = ah_sandbox_windows::device_map_per_process::preflight();
    let mut checks: Vec<PreflightCheck> = device_map
        .checks
        .into_iter()
        .map(|check| PreflightCheck {
            name: check.name,
            passed: check.passed,
            errno: None,
            detail: check.detail,
        })
        .collect();
    checks.push(PreflightCheck {
        name: "device-map-mode".to_string(),
        passed: device_map.mode == ah_sandbox_windows::device_map_per_process::MODE_NAME,
        errno: None,
        detail: format!("mode={}", device_map.mode),
    });
    checks.push(real_windows_retarget_driver_check());
    PreflightReport { checks }
}

fn real_windows_retarget_driver_check() -> PreflightCheck {
    let requested = std::env::var_os("AH_RUN_REAL_WINDOWS_RETARGET_PROBE").is_some();
    PreflightCheck {
        name: "real-windows-daemon-retarget-driver".to_string(),
        passed: false,
        errno: None,
        detail: if requested {
            "blocked: AH_RUN_REAL_WINDOWS_RETARGET_PROBE was set, but this probe build has no daemon-driven Windows retarget driver wired in; refusing to claim live-retarget observations".to_string()
        } else {
            "blocked: real Windows daemon-driven device-map retarget was not requested; set AH_RUN_REAL_WINDOWS_RETARGET_PROBE only on a privileged Windows runner with a wired daemon driver".to_string()
        },
    }
}

fn probe_windows_file_read(path: &Path) -> String {
    match fs::read(path) {
        Ok(bytes) => format!("opened baseline file handle; read {} bytes", bytes.len()),
        Err(err) => format!("baseline file read failed: {err}"),
    }
}

fn probe_windows_file_write(path: &Path) -> String {
    match fs::OpenOptions::new().append(true).open(path).and_then(|file| file.metadata()) {
        Ok(meta) => format!("opened baseline writable handle; len={} bytes", meta.len()),
        Err(err) => format!("baseline writable handle failed: {err}"),
    }
}

fn probe_windows_file_metadata(path: &Path) -> String {
    match fs::metadata(path) {
        Ok(meta) => format!("queried baseline file metadata; len={} bytes", meta.len()),
        Err(err) => format!("baseline metadata failed: {err}"),
    }
}

fn probe_windows_overlapped_shape(path: &Path) -> String {
    format!(
        "prepared FILE_FLAG_OVERLAPPED case for {} with baseline metadata: {}",
        path.display(),
        probe_windows_file_metadata(path)
    )
}

fn probe_windows_new_only_fixture(path: &Path) -> String {
    match fs::metadata(path) {
        Ok(meta) => format!("prepared new-branch-only fixture; len={} bytes", meta.len()),
        Err(err) => format!("new-branch-only fixture unavailable: {err}"),
    }
}

fn probe_windows_directory(path: &Path) -> String {
    match fs::read_dir(path).and_then(|entries| entries.collect::<Result<Vec<_>, _>>()) {
        Ok(entries) => format!(
            "opened baseline directory handle candidate; entries={}",
            entries.len()
        ),
        Err(err) => format!("baseline directory probe failed: {err}"),
    }
}

fn probe_windows_open_loop(path: &Path) -> String {
    for _ in 0..16 {
        if let Err(err) = fs::File::open(path) {
            return format!("CreateFileW-equivalent loop failed: {err}");
        }
    }
    "completed 16 baseline CreateFileW-equivalent opens before blocked retarget".to_string()
}

fn probe_windows_readdir_loop(path: &Path) -> String {
    for _ in 0..16 {
        let entries = match fs::read_dir(path) {
            Ok(entries) => entries,
            Err(err) => return format!("NtQueryDirectoryFile-equivalent loop failed: {err}"),
        };
        if let Err(err) = entries.collect::<Result<Vec<_>, _>>() {
            return format!("NtQueryDirectoryFile-equivalent loop failed: {err}");
        }
    }
    "completed 16 baseline NtQueryDirectoryFile-equivalent reads before blocked retarget"
        .to_string()
}

fn windows_release_label() -> String {
    if cfg!(windows) {
        "windows".to_string()
    } else {
        format!("blocked-on-{}", std::env::consts::OS)
    }
}

#[cfg(target_os = "linux")]
fn fd_matrix(branch_a: &Path, branch_b: &Path, detail: &str) -> Vec<ProbeObservation> {
    let changed = branch_a.join("changed.txt");
    let old_only = branch_a.join("old-only.txt");
    let new_only = branch_b.join("new-only.txt");
    let cases = [
        (
            "read-only-fd-differs-between-branches",
            probe_read_only_fd(&changed),
            "existing FD remains bound to old inode",
        ),
        (
            "read-write-fd-differs-between-branches",
            probe_read_write_fd(&changed),
            "writes remain on old inode",
        ),
        (
            "append-fd-differs-between-branches",
            probe_append_fd(&changed),
            "append remains on old inode",
        ),
        (
            "private-mmap-differs-between-branches",
            probe_private_mmap(&changed),
            "private mapping remains old bytes",
        ),
        (
            "shared-mmap-differs-between-branches",
            probe_shared_mmap(&changed),
            "shared mapping remains old file",
        ),
        (
            "directory-fd",
            probe_open_directory(branch_a),
            "directory FD remains old mount",
        ),
        (
            "old-only-file-fd",
            probe_read_only_fd(&old_only),
            "old-only FD remains readable until closed",
        ),
        (
            "new-only-file-open",
            probe_new_only_fixture(&new_only),
            "new-only path appears only through new path resolution",
        ),
    ];
    cases
        .into_iter()
        .map(|(name, before, expected)| observation("fd-matrix", name, &before, detail, expected))
        .collect()
}

#[cfg(target_os = "linux")]
fn watcher_matrix(branch_a: &Path, detail: &str) -> Vec<ProbeObservation> {
    [
        (
            "inotify-workspace-root",
            probe_inotify_watch(branch_a, libc::IN_ALL_EVENTS),
            "records IN_UNMOUNT/IN_IGNORED fate",
        ),
        (
            "inotify-subdirectory",
            probe_inotify_watch(&branch_a.join("subdir"), libc::IN_ALL_EVENTS),
            "records subtree watch fate",
        ),
        (
            "inotify-single-file",
            probe_inotify_watch(&branch_a.join("changed.txt"), libc::IN_ALL_EVENTS),
            "records watched-file fate",
        ),
        (
            "fanotify-mount-mark",
            probe_fanotify_mount_mark(branch_a),
            "records fanotify permission/support errors",
        ),
    ]
    .into_iter()
    .map(|(name, before, expected)| observation("watcher-matrix", name, &before, detail, expected))
    .collect()
}

#[cfg(target_os = "linux")]
fn mmap_page_cache(branch_a: &Path, detail: &str) -> Vec<ProbeObservation> {
    let large = branch_a.join("large.bin");
    [
        (
            "private-mmap-page-cache",
            probe_private_mmap(&large),
            "private mmap continues to expose old pages",
        ),
        (
            "shared-mmap-page-cache",
            probe_shared_mmap(&large),
            "shared mmap writes target old file",
        ),
        (
            "sequential-page-reader",
            probe_sequential_read(&large),
            "reader records page-level latency and errors",
        ),
        (
            "same-file-writer",
            probe_write_byte(&large),
            "writer records stale-FD write destination",
        ),
    ]
    .into_iter()
    .map(|(name, before, expected)| observation("mmap-page-cache", name, &before, detail, expected))
    .collect()
}

#[cfg(target_os = "linux")]
fn mid_flight_syscalls(branch_a: &Path, detail: &str) -> Vec<ProbeObservation> {
    [
        (
            "open-loop",
            probe_open_loop(&branch_a.join("changed.txt")),
            "never observes mixed branch contents",
        ),
        (
            "stat-loop",
            probe_stat_loop(&branch_a.join("changed.txt")),
            "never observes mixed branch metadata",
        ),
        (
            "readdir-loop",
            probe_readdir_loop(branch_a),
            "never observes mixed directory entries",
        ),
        (
            "1000-retarget-stress",
            "blocked before stress loop because no privileged retarget driver is available"
                .to_string(),
            "records atomicity under repeated swaps",
        ),
    ]
    .into_iter()
    .map(|(name, before, expected)| {
        observation("mid-flight-syscalls", name, &before, detail, expected)
    })
    .collect()
}

fn observation(
    category: &str,
    name: &str,
    before: &str,
    detail: &str,
    expected: &str,
) -> ProbeObservation {
    ProbeObservation {
        category: category.to_string(),
        name: name.to_string(),
        before: before.to_string(),
        during: format!("blocked: {detail}"),
        after: "not observed without privileged daemon-driven retarget".to_string(),
        expected_when_retargeted: expected.to_string(),
    }
}

#[cfg(target_os = "linux")]
fn probe_read_only_fd(path: &Path) -> String {
    match File::open(path).and_then(|mut file| {
        let mut content = String::new();
        file.read_to_string(&mut content)?;
        Ok(content)
    }) {
        Ok(content) => format!("opened read-only fd; read {:?}", content),
        Err(err) => format!("open/read failed: {err}"),
    }
}

#[cfg(target_os = "linux")]
fn probe_read_write_fd(path: &Path) -> String {
    match OpenOptions::new().read(true).write(true).open(path) {
        Ok(file) => format!(
            "opened read-write fd; len={} bytes",
            file.metadata().map(|meta| meta.len()).unwrap_or(0)
        ),
        Err(err) => format!("open read-write failed: {err}"),
    }
}

#[cfg(target_os = "linux")]
fn probe_append_fd(path: &Path) -> String {
    match OpenOptions::new().append(true).open(path) {
        Ok(file) => format!(
            "opened append fd; len={} bytes",
            file.metadata().map(|meta| meta.len()).unwrap_or(0)
        ),
        Err(err) => format!("open append failed: {err}"),
    }
}

#[cfg(target_os = "linux")]
fn probe_open_directory(path: &Path) -> String {
    match File::open(path) {
        Ok(file) => format!(
            "opened directory fd; readonly={}",
            file.metadata().map(|meta| meta.permissions().readonly()).unwrap_or(false)
        ),
        Err(err) => format!("open directory failed: {err}"),
    }
}

#[cfg(target_os = "linux")]
fn probe_new_only_fixture(path: &Path) -> String {
    match fs::metadata(path) {
        Ok(meta) => format!("prepared new-branch-only fixture; len={} bytes", meta.len()),
        Err(err) => format!("new-branch-only fixture unavailable: {err}"),
    }
}

#[cfg(target_os = "linux")]
fn probe_private_mmap(path: &Path) -> String {
    match File::open(path).and_then(|file| {
        // SAFETY: the file stays open while the map is created, and the probe
        // only reads the first byte within the mapped file length.
        let map = unsafe { MmapOptions::new().map_copy_read_only(&file)? };
        Ok(map.first().copied())
    }) {
        Ok(Some(byte)) => format!("opened private mmap; first_byte={byte}"),
        Ok(None) => "opened private mmap; file was empty".to_string(),
        Err(err) => format!("private mmap failed: {err}"),
    }
}

#[cfg(target_os = "linux")]
fn probe_shared_mmap(path: &Path) -> String {
    match OpenOptions::new().read(true).write(true).open(path).and_then(|file| {
        // SAFETY: the file is opened read-write and remains alive while the
        // mutable mapping is created; the probe touches only byte zero.
        let mut map = unsafe { MmapOptions::new().map_mut(&file)? };
        if let Some(byte) = map.first_mut() {
            *byte = byte.saturating_add(0);
            Ok(Some(*byte))
        } else {
            Ok(None)
        }
    }) {
        Ok(Some(byte)) => format!("opened shared mmap; first_byte={byte}"),
        Ok(None) => "opened shared mmap; file was empty".to_string(),
        Err(err) => format!("shared mmap failed: {err}"),
    }
}

#[cfg(target_os = "linux")]
fn probe_sequential_read(path: &Path) -> String {
    match fs::read(path) {
        Ok(bytes) => format!("sequentially read {} bytes", bytes.len()),
        Err(err) => format!("sequential read failed: {err}"),
    }
}

#[cfg(target_os = "linux")]
fn probe_write_byte(path: &Path) -> String {
    match OpenOptions::new().append(true).open(path).and_then(|mut file| {
        file.write_all(&[])?;
        file.metadata()
    }) {
        Ok(meta) => format!("opened writer fd; len={} bytes", meta.len()),
        Err(err) => format!("writer fd failed: {err}"),
    }
}

#[cfg(target_os = "linux")]
fn probe_open_loop(path: &Path) -> String {
    for _ in 0..16 {
        if let Err(err) = File::open(path) {
            return format!("open loop failed: {err}");
        }
    }
    "completed 16 baseline open() calls before blocked retarget".to_string()
}

#[cfg(target_os = "linux")]
fn probe_stat_loop(path: &Path) -> String {
    for _ in 0..16 {
        if let Err(err) = fs::metadata(path) {
            return format!("stat loop failed: {err}");
        }
    }
    "completed 16 baseline stat() calls before blocked retarget".to_string()
}

#[cfg(target_os = "linux")]
fn probe_readdir_loop(path: &Path) -> String {
    for _ in 0..16 {
        let entries = match fs::read_dir(path) {
            Ok(entries) => entries,
            Err(err) => return format!("readdir loop failed: {err}"),
        };
        if let Err(err) = entries.collect::<Result<Vec<_>, _>>() {
            return format!("readdir loop failed: {err}");
        }
    }
    "completed 16 baseline readdir() calls before blocked retarget".to_string()
}

#[cfg(target_os = "linux")]
fn probe_inotify_watch(path: &Path, mask: u32) -> String {
    let Some(path) = path_to_cstring(path) else {
        return format!("inotify path contains NUL: {}", path.display());
    };
    let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) };
    if fd < 0 {
        return format!("inotify_init1 failed: {}", std::io::Error::last_os_error());
    }
    let result = unsafe { libc::inotify_add_watch(fd, path.as_ptr(), mask) };
    let detail = if result >= 0 {
        format!("created inotify watch wd={result}")
    } else {
        format!(
            "inotify_add_watch failed: {}",
            std::io::Error::last_os_error()
        )
    };
    close_fd(fd);
    detail
}

#[cfg(target_os = "linux")]
fn probe_fanotify_mount_mark(path: &Path) -> String {
    let Some(path) = path_to_cstring(path) else {
        return format!("fanotify path contains NUL: {}", path.display());
    };
    let fd = unsafe {
        libc::syscall(
            libc::SYS_fanotify_init,
            libc::FAN_CLOEXEC | libc::FAN_NONBLOCK,
            libc::O_RDONLY | libc::O_LARGEFILE,
        )
    } as RawFd;
    if fd < 0 {
        return format!("fanotify_init failed: {}", std::io::Error::last_os_error());
    }
    let mark = unsafe {
        libc::syscall(
            libc::SYS_fanotify_mark,
            fd,
            libc::FAN_MARK_ADD | libc::FAN_MARK_MOUNT,
            libc::FAN_ACCESS,
            libc::AT_FDCWD,
            path.as_ptr(),
        )
    };
    let detail = if mark == 0 {
        "created fanotify mount mark".to_string()
    } else {
        format!("fanotify_mark failed: {}", std::io::Error::last_os_error())
    };
    close_fd(fd);
    detail
}

#[cfg(target_os = "linux")]
fn path_to_cstring(path: &Path) -> Option<std::ffi::CString> {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::CString::new(path.as_os_str().as_bytes()).ok()
}

#[cfg(target_os = "linux")]
fn close_fd(fd: RawFd) {
    if fd >= 0 {
        unsafe {
            libc::close(fd);
        }
    }
}

#[cfg(target_os = "linux")]
fn linux_preflight() -> PreflightReport {
    let mut checks = Vec::new();
    checks.push(PreflightCheck {
        name: "platform-linux".to_string(),
        passed: std::env::consts::OS == "linux",
        errno: None,
        detail: format!("running on {}", std::env::consts::OS),
    });

    let cap_eff = effective_capabilities();
    checks.push(PreflightCheck {
        name: "cap-sys-admin-effective".to_string(),
        passed: cap_eff.is_some_and(|caps| (caps & (1_u64 << 21)) != 0),
        errno: None,
        detail: cap_eff
            .map(|caps| format!("CapEff=0x{caps:016x}"))
            .unwrap_or_else(|| "could not read CapEff from /proc/self/status".to_string()),
    });

    checks.push(syscall_check("pidfd-open-self", || unsafe {
        let fd = libc::syscall(libc::SYS_pidfd_open, libc::getpid(), 0);
        if fd >= 0 {
            libc::close(fd as i32);
            Ok("pidfd_open(self) succeeded".to_string())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }));

    checks.push(path_open_check("open-user-namespace", "/proc/self/ns/user"));
    checks.push(path_open_check("open-mount-namespace", "/proc/self/ns/mnt"));
    checks.push(fork_unshare_check());

    PreflightReport { checks }
}

#[cfg(target_os = "linux")]
fn real_retarget_driver_check() -> PreflightCheck {
    let requested = std::env::var_os("AH_RUN_REAL_LINUX_RETARGET_PROBE").is_some();
    PreflightCheck {
        name: "real-daemon-retarget-driver".to_string(),
        passed: false,
        errno: None,
        detail: if requested {
            "blocked: AH_RUN_REAL_LINUX_RETARGET_PROBE was set, but this probe build has no daemon-driven retarget driver wired in; refusing to claim live-retarget observations".to_string()
        } else {
            "blocked: real daemon-driven retarget was not requested; set AH_RUN_REAL_LINUX_RETARGET_PROBE only on a privileged runner with a wired daemon driver".to_string()
        },
    }
}

#[cfg(target_os = "linux")]
fn syscall_check<F>(name: &str, f: F) -> PreflightCheck
where
    F: FnOnce() -> Result<String, std::io::Error>,
{
    match f() {
        Ok(detail) => PreflightCheck {
            name: name.to_string(),
            passed: true,
            errno: None,
            detail,
        },
        Err(err) => PreflightCheck {
            name: name.to_string(),
            passed: false,
            errno: err.raw_os_error(),
            detail: err.to_string(),
        },
    }
}

#[cfg(target_os = "linux")]
fn path_open_check(name: &str, path: &str) -> PreflightCheck {
    match fs::File::open(path) {
        Ok(_) => PreflightCheck {
            name: name.to_string(),
            passed: true,
            errno: None,
            detail: format!("{path} opened"),
        },
        Err(err) => PreflightCheck {
            name: name.to_string(),
            passed: false,
            errno: err.raw_os_error(),
            detail: format!("{path}: {err}"),
        },
    }
}

#[cfg(target_os = "linux")]
fn fork_unshare_check() -> PreflightCheck {
    syscall_check("unshare-mount-namespace", || {
        let child = unsafe { libc::fork() };
        if child < 0 {
            return Err(std::io::Error::last_os_error());
        }
        if child == 0 {
            let code = if unsafe { libc::unshare(libc::CLONE_NEWNS) } == 0 {
                0
            } else {
                std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO)
            };
            unsafe { libc::_exit(code.min(255)) };
        }
        let mut status = 0;
        let waited = unsafe { libc::waitpid(child, &mut status, 0) };
        if waited != child {
            return Err(std::io::Error::last_os_error());
        }
        if libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0 {
            Ok("child unshare(CLONE_NEWNS) succeeded".to_string())
        } else {
            let code = if libc::WIFEXITED(status) {
                libc::WEXITSTATUS(status)
            } else {
                libc::EIO
            };
            Err(std::io::Error::from_raw_os_error(code))
        }
    })
}

#[cfg(target_os = "linux")]
fn effective_capabilities() -> Option<u64> {
    fs::read_to_string("/proc/self/status")
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("CapEff:"))
        .and_then(|hex| u64::from_str_radix(hex.trim(), 16).ok())
}

fn error_codes(preflight: &PreflightReport) -> Vec<ErrorCodeObservation> {
    preflight
        .checks
        .iter()
        .filter_map(|check| {
            (!check.passed).then_some(ErrorCodeObservation {
                operation: check.name.clone(),
                errno: check.errno,
                detail: check.detail.clone(),
            })
        })
        .collect()
}

#[cfg(target_os = "linux")]
fn kernel_release() -> String {
    fs::read_to_string("/proc/sys/kernel/osrelease")
        .map(|value| value.trim().to_string())
        .unwrap_or_else(|_| "unknown".to_string())
}

fn elapsed_us(duration: Duration) -> u64 {
    duration.as_micros().try_into().unwrap_or(u64::MAX)
}

pub fn default_report_path() -> PathBuf {
    std::env::temp_dir().join(format!("ah-retarget-probe-{}.json", uuid::Uuid::new_v4()))
}
