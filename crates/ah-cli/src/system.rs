// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
#![allow(clippy::disallowed_methods)] // System command prints human-readable output by design

//! `ah system` — Platform-level system configuration commands.
//!
//! Groups operations that configure the host OS for Agent Harbor, such as
//! enabling the FSKit extension on macOS.

use anyhow::Result;
use clap::{Subcommand, ValueEnum};
use std::path::PathBuf;

pub mod check_macos_install;

#[cfg(target_os = "macos")]
const ENV_AGENTHARBORFS_BUMP_BACKING_DIR: &str = "AGENTHARBORFS_BUMP_BACKING_DIR";

/// Backstore selection for `create-fskit-image`. Mirrors
/// [`agentharborfs::hdiutil::FskitBackstore`] for clap's value-enum derivation.
#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum FskitBackstoreArg {
    /// Default kernel-offloaded path (used by the production FSKit mount).
    /// File content lives on the device, served by the bump allocator.
    Default,
    /// User-space `InMemoryBackend` path. Writes the FSKit InMemory marker
    /// at offset 0 so the FSKit extension's `loadResource` opts the mount
    /// out of `FSVolumeKernelOffloadedIOOperations`.
    InMemory,
}

#[derive(Subcommand, Clone)]
pub enum SystemCommands {
    /// Enable platform-specific system extensions (e.g. FSKit on macOS)
    EnableExtensions,
    /// Create (or re-tag) a sparse FSKit backing image, optionally writing the
    /// InMemory backstore marker so the FSKit extension serves the volume via
    /// user-space `ReadWriteOperations` rather than `blockmapFile`.
    ///
    /// Equivalent to `mkfile -n <SIZE> <PATH>` plus, when `--backstore
    /// in-memory`, writing the magic marker that
    /// [`agentharborfs::modes::FSKIT_INMEMORY_BACKSTORE_MARKER`] declares. Used by
    /// `scripts/create-test-filesystems.sh` to provision the persistent
    /// FSKit test mounts; safe for any caller that needs the same shape.
    CreateFskitImage {
        /// Output path for the sparse backing image. Created if it doesn't
        /// exist; if it exists and matches the requested size, only the
        /// marker (if any) is rewritten so this command is idempotent.
        #[arg(value_name = "PATH")]
        path: PathBuf,

        /// Capacity in megabytes. The file is sparse (`mkfile -n`) so
        /// actual disk usage is negligible until written through.
        #[arg(long, value_name = "MB")]
        capacity_mb: u32,

        /// Backstore selection. Defaults to the kernel-offloaded path.
        #[arg(long, value_enum, default_value_t = FskitBackstoreArg::Default)]
        backstore: FskitBackstoreArg,
    },
    /// Attach an FSKit backing image as a raw block device and mount it via
    /// `mount -F -t AgentHarborFS`. Idempotent: if the mount point is
    /// already mounted, nothing happens.
    ///
    /// On the first attempt after deploying a new extension `mount -F` may
    /// fail because `fskit_agent` has a stale extension cache; this command
    /// sends `SIGHUP` to `fskit_agent` and retries once before giving up.
    MountFskitImage {
        /// Path to the sparse backing image (must exist).
        #[arg(long, value_name = "PATH")]
        image: PathBuf,

        /// Mount point. Created if it doesn't exist.
        #[arg(long, value_name = "PATH")]
        mount_point: PathBuf,

        /// Optional file to write the resulting device path
        /// (e.g. `/dev/disk7`) so a later `unmount-fskit` can detach it.
        #[arg(long, value_name = "PATH")]
        device_file: Option<PathBuf>,
    },
    /// Unmount an FSKit volume and optionally detach the underlying block
    /// device. Idempotent: missing mount or device is treated as success.
    UnmountFskit {
        /// Mount point to unmount.
        #[arg(long, value_name = "PATH")]
        mount_point: PathBuf,

        /// Optional file containing the device path written by
        /// `mount-fskit-image`. When provided the file is consumed: the
        /// device is detached and the file removed.
        #[arg(long, value_name = "PATH")]
        device_file: Option<PathBuf>,

        /// If set, also delete the backing image after detach.
        #[arg(long, value_name = "PATH")]
        remove_image: Option<PathBuf>,
    },
    /// Configure the BumpAllocator backstore on an already-mounted FSKit
    /// volume by writing the `user.afs.backstore` xattr. The extension
    /// allocates an internal temp file of `--capacity-mb` megabytes
    /// (sandbox-safe; the extension can't open device paths by path).
    ConfigureFskitBackstore {
        /// Mount point of an FSKit volume.
        #[arg(value_name = "MOUNT_POINT")]
        mount_point: PathBuf,

        /// BumpAllocator capacity in megabytes.
        #[arg(long, value_name = "MB")]
        capacity_mb: u64,

        /// Block size in bytes (typically 4096).
        #[arg(long, default_value_t = 4096)]
        block_size: u64,
    },
    /// Check whether this host can run AgentHarborFS-FUSE in passthrough mode.
    ///
    /// FUSE passthrough lets the kernel route `read(2)`/`write(2)` for a
    /// FUSE-served file descriptor directly to a backing file, bypassing
    /// the userspace FUSE daemon for the hot I/O path.  It's the
    /// canonical fix for the cross-process read-after-write race that
    /// has shown up as flaky `E0463: can't find crate` on the AgentHarborFS
    /// bench.
    ///
    /// Prerequisites (Linux):
    /// - kernel ≥ 6.9 (FUSE passthrough first shipped in 6.9)
    /// - `CONFIG_FUSE_PASSTHROUGH=y` (or `=m`) in the running kernel
    /// - `/dev/fuse` accessible to the FUSE daemon
    /// - The FUSE daemon process holds `CAP_SYS_ADMIN` on its `/dev/fuse`
    ///   fd (the agent-harbor daemon already runs as root via
    ///   `sudo systemd-run`, so this is automatic).
    ///
    /// Exit code 0 = all prerequisites satisfied; non-zero = something
    /// to fix.  Each failed check prints an actionable next step.
    CheckFusePassthrough,
    /// macOS-only: perform the reboot-free `fskitd` reset via the privileged
    /// daemon (Task-Resource-Management M0).
    ///
    /// The root `ah-fs-snapshots-daemon` detects phantom `livefsd`
    /// registrations + `fskitd` descriptor exhaustion, refuses if a live
    /// `AgentHarborFS` mount is present, then `killall fskitd`, clears the stale
    /// `livefsd` registry while it is down, and reclaims the now-unpinned cache
    /// attachments. Without `--force` it is a no-op unless a reset is warranted.
    /// This replaces the `scripts/reset-fskitd.sh` escalation for daemon-managed
    /// hosts.
    ResetFskitd {
        /// Reset even if no phantoms/exhaustion are detected. The live-mount
        /// safety gate still applies (a live `AgentHarborFS` mount always
        /// refuses the reset).
        #[arg(long)]
        force: bool,
    },
    /// macOS-only: recover a WEDGED AgentHarborFS FSKit stack via the privileged
    /// daemon — the escalation for the case `reset-fskitd` refuses (a live, but
    /// actually deadlocked/unkillable, `AgentHarborFS` mount). Kills the hung
    /// `AgentHarborFSKitExtension`, force-unmounts live mounts + detaches devices,
    /// then resets `fskitd`. No `sudo` needed (the daemon runs as root).
    RecoverAgentHarborFsWedge,
    /// macOS: check the installed app end to end after a deploy or install
    /// (specs/Packaging.md PKG-AREQ8 items 4 to 7 and 12).
    ///
    /// Checks the app's signature, team and notarization; the FSKit
    /// extension's enablement; a real FSKit mount, write, snapshot and branch
    /// under your home (removed afterwards); the Background Process login
    /// item and the privileged daemon running the installed build; and the
    /// embedded provisioning profiles' expiry (a warning from 30 days out,
    /// written as a node-exporter metric; a failure once expired).
    ///
    /// Prints one line per component: `agent-harbor: ok:`,
    /// `agent-harbor: DEPLOY CHECK FAILED:`, `agent-harbor: DEPLOY CHECK WARNING:`
    /// or `agent-harbor: pending consent:` (a step waiting for an
    /// administrator or a System Settings switch, with what to do). Writes the
    /// JSON report (`agent-harbor.check-macos-install.v1`) to `--report`.
    ///
    /// Exit status: 1 when any component failed; 0 otherwise, also with
    /// warnings or pending consents; 2 for a usage error.
    CheckMacosInstall {
        /// The installed app bundle to check.
        #[arg(long, value_name = "PATH", default_value = ah_macos_install_check::DEFAULT_APP_PATH)]
        app: PathBuf,

        /// Require this signing team for the app and the running processes.
        /// Without it, the app must be signed by a team, and the processes by
        /// the same one.
        #[arg(long, value_name = "TEAM_ID")]
        team_id: Option<String>,

        /// Print the JSON report on stdout; the human lines go to stderr.
        #[arg(long)]
        json: bool,

        /// Where to write the JSON report
        /// [default: ~/.local/state/agent-harbor/check-macos-install.json].
        #[arg(long, value_name = "PATH")]
        report: Option<PathBuf>,

        /// The node-exporter textfile directory for the profile-expiry metric;
        /// nothing is written when it does not exist.
        #[arg(long, value_name = "DIR", default_value = ah_macos_install_check::DEFAULT_TEXTFILE_DIR)]
        textfile_dir: PathBuf,
    },
}

impl SystemCommands {
    pub async fn run(self) -> Result<()> {
        match self {
            SystemCommands::EnableExtensions => enable_extensions().await,
            SystemCommands::CreateFskitImage {
                path,
                capacity_mb,
                backstore,
            } => create_fskit_image(path, capacity_mb, backstore).await,
            SystemCommands::MountFskitImage {
                image,
                mount_point,
                device_file,
            } => mount_fskit_image(image, mount_point, device_file).await,
            SystemCommands::UnmountFskit {
                mount_point,
                device_file,
                remove_image,
            } => unmount_fskit(mount_point, device_file, remove_image).await,
            SystemCommands::ConfigureFskitBackstore {
                mount_point,
                capacity_mb,
                block_size,
            } => configure_fskit_backstore(mount_point, capacity_mb, block_size).await,
            SystemCommands::CheckFusePassthrough => check_fuse_passthrough().await,
            SystemCommands::ResetFskitd { force } => reset_fskitd(force).await,
            SystemCommands::RecoverAgentHarborFsWedge => recover_agentharborfs_wedge().await,
            SystemCommands::CheckMacosInstall {
                app,
                team_id,
                json,
                report,
                textfile_dir,
            } => {
                check_macos_install::run(check_macos_install::Args {
                    app,
                    team_id,
                    json,
                    report,
                    textfile_dir,
                })
                .await
            }
        }
    }
}

/// Ask the privileged daemon to perform the reboot-free `fskitd` reset
/// (Task-Resource-Management M0). Prints the daemon's status message; a refusal
/// (e.g. a live `AgentHarborFS` mount) or transport failure is surfaced as an
/// error.
#[cfg(target_os = "macos")]
async fn reset_fskitd(force: bool) -> Result<()> {
    use ah_fs_snapshots_daemon::client::DaemonClient;

    let client = DaemonClient::new();
    // The client I/O is blocking; run it off the async runtime.
    let outcome: std::result::Result<String, ah_fs_snapshots_daemon::client::DaemonError> =
        tokio::task::spawn_blocking(move || client.reset_fskitd(force))
            .await
            .map_err(|e| anyhow::anyhow!("fskitd reset task failed to join: {e}"))?;

    match outcome {
        Ok(message) => {
            println!("{message}");
            Ok(())
        }
        Err(err) => {
            anyhow::bail!("fskitd reset failed: {err}");
        }
    }
}

#[cfg(not(target_os = "macos"))]
async fn reset_fskitd(_force: bool) -> Result<()> {
    anyhow::bail!("ah system reset-fskitd is only supported on macOS");
}

/// Ask the privileged daemon to recover a wedged AgentHarborFS FSKit stack (kill the
/// hung extension, force-unmount live mounts, reset fskitd). Prints the daemon's
/// step summary. macOS-only.
#[cfg(target_os = "macos")]
async fn recover_agentharborfs_wedge() -> Result<()> {
    use ah_fs_snapshots_daemon::client::DaemonClient;

    let client = DaemonClient::new();
    let outcome: std::result::Result<String, ah_fs_snapshots_daemon::client::DaemonError> =
        tokio::task::spawn_blocking(move || client.recover_agentharborfs_wedge())
            .await
            .map_err(|e| anyhow::anyhow!("recover-agentharborfs-wedge task failed to join: {e}"))?;

    match outcome {
        Ok(message) => {
            println!("{message}");
            Ok(())
        }
        Err(err) => {
            anyhow::bail!("AgentHarborFS wedge recovery failed: {err}");
        }
    }
}

#[cfg(not(target_os = "macos"))]
async fn recover_agentharborfs_wedge() -> Result<()> {
    anyhow::bail!("ah system recover-agentharborfs-wedge is only supported on macOS");
}

/// Result of one prerequisite check.  `ok` is true when the check passed
/// (the prerequisite is satisfied); `detail` is a short, actionable
/// description shown to the user regardless of outcome.
#[cfg(target_os = "linux")]
struct CheckResult {
    label: &'static str,
    ok: bool,
    detail: String,
}

#[cfg(target_os = "linux")]
async fn check_fuse_passthrough() -> Result<()> {
    // CAP_SYS_ADMIN is informational only: we can't run a CAP_SYS_ADMIN
    // op here from the CLI; instead we report whether the calling
    // process *appears* privileged.  The real check is the daemon's
    // own ability to negotiate `FUSE_PASSTHROUGH` at session init,
    // which the daemon log will report.
    let checks: Vec<CheckResult> = vec![
        check_kernel_version(),
        check_kernel_config(),
        check_dev_fuse(),
        check_cap_sys_admin_hint(),
    ];

    let mut all_ok = true;
    for c in &checks {
        let mark = if c.ok { "✓" } else { "✗" };
        println!("{mark} {}: {}", c.label, c.detail);
        all_ok &= c.ok;
    }

    if all_ok {
        println!();
        println!(
            "All prerequisites satisfied.  Passthrough is enabled by default in \
             agent-harbor's FUSE host; on the next daemon restart"
        );
        println!("    just clean-restart-ah-fs-snapshots-daemon");
        println!(
            "verify negotiation by inspecting the FUSE host log for the line \
             `Passthrough capability negotiated with kernel`:"
        );
        println!(
            "    cat \"$(target/release/ah-fs-snapshots-daemonctl print-log-dir)/../fuse-runtime/agentharborfs-fuse-host.log\""
        );
        println!(
            "(Set `AGENTHARBORFS_FUSE_PASSTHROUGH=0` to disable as a kill switch for ad-hoc runs.)"
        );
        Ok(())
    } else {
        println!();
        eprintln!(
            "One or more prerequisites failed; FUSE passthrough is not available on this host."
        );
        eprintln!("See the per-check `detail` line above for next steps.");
        std::process::exit(1);
    }
}

#[cfg(not(target_os = "linux"))]
async fn check_fuse_passthrough() -> Result<()> {
    println!("FUSE passthrough is a Linux-only kernel feature (≥ 6.9).");
    println!("On macOS, AgentHarborFS uses FSKit instead; on Windows, WinFsp.");
    Ok(())
}

#[cfg(target_os = "linux")]
fn check_kernel_version() -> CheckResult {
    let release = std::fs::read_to_string("/proc/sys/kernel/osrelease")
        .unwrap_or_else(|_| String::from("<unknown>"));
    let release_trim = release.trim();
    let parsed = release_trim
        .split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .take(2)
        .filter_map(|s| s.parse::<u32>().ok())
        .collect::<Vec<_>>();
    let ok = parsed.len() == 2 && (parsed[0] > 6 || (parsed[0] == 6 && parsed[1] >= 9));
    let detail = if ok {
        format!("kernel {release_trim} (≥ 6.9)")
    } else {
        format!(
            "kernel {release_trim} — FUSE passthrough requires 6.9 or newer. \
             Upgrade your distro kernel; on NixOS, set `boot.kernelPackages = pkgs.linuxPackages_latest`."
        )
    };
    CheckResult {
        label: "kernel version",
        ok,
        detail,
    }
}

#[cfg(target_os = "linux")]
fn check_kernel_config() -> CheckResult {
    use std::io::Read;
    // Try `/proc/config.gz` first (most common), then `/boot/config-<release>`.
    let release = std::fs::read_to_string("/proc/sys/kernel/osrelease")
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let candidates: Vec<std::path::PathBuf> = vec![
        std::path::PathBuf::from("/proc/config.gz"),
        std::path::PathBuf::from(format!("/boot/config-{}", release)),
    ];

    let mut config_text = None;
    for path in &candidates {
        if !path.exists() {
            continue;
        }
        let bytes = match std::fs::read(path) {
            Ok(b) => b,
            Err(_) => continue,
        };
        if path.extension().and_then(|s| s.to_str()) == Some("gz") {
            let mut dec = flate2::read::GzDecoder::new(&bytes[..]);
            let mut s = String::new();
            if dec.read_to_string(&mut s).is_ok() {
                config_text = Some(s);
                break;
            }
        } else if let Ok(s) = std::str::from_utf8(&bytes) {
            config_text = Some(s.to_string());
            break;
        }
    }

    match config_text {
        Some(text) => {
            let has_y = text.lines().any(|l| l == "CONFIG_FUSE_PASSTHROUGH=y");
            let has_m = text.lines().any(|l| l == "CONFIG_FUSE_PASSTHROUGH=m");
            if has_y || has_m {
                CheckResult {
                    label: "CONFIG_FUSE_PASSTHROUGH",
                    ok: true,
                    detail: format!("={}", if has_y { "y (built-in)" } else { "m (module)" }),
                }
            } else {
                CheckResult {
                    label: "CONFIG_FUSE_PASSTHROUGH",
                    ok: false,
                    detail: "not enabled in the running kernel — rebuild the kernel with \
                             `CONFIG_FUSE_PASSTHROUGH=y` (or install a distro kernel that ships it; \
                             mainline ≥ 6.9 enables it by default)."
                        .to_string(),
                }
            }
        }
        None => CheckResult {
            label: "CONFIG_FUSE_PASSTHROUGH",
            ok: false,
            detail: "could not read /proc/config.gz or /boot/config-<release>; \
                     cannot determine whether passthrough is compiled in. \
                     If the daemon's `Passthrough capability negotiated with kernel` log line \
                     appears at startup, it's there."
                .to_string(),
        },
    }
}

#[cfg(target_os = "linux")]
fn check_dev_fuse() -> CheckResult {
    let path = std::path::Path::new("/dev/fuse");
    if !path.exists() {
        return CheckResult {
            label: "/dev/fuse",
            ok: false,
            detail: "missing — load the fuse module (`sudo modprobe fuse`) or \
                     install your distro's `fuse3` package."
                .to_string(),
        };
    }
    // Try opening it read-write.  We close immediately; the goal is just
    // to confirm the calling user can.
    match std::fs::OpenOptions::new().read(true).write(true).open(path) {
        Ok(_) => CheckResult {
            label: "/dev/fuse",
            ok: true,
            detail: "openable".to_string(),
        },
        Err(err) => CheckResult {
            label: "/dev/fuse",
            ok: false,
            detail: format!(
                "open failed: {err} — either the file's mode excludes your uid \
                 (typical default is 0666 = world-rw; check `ls -l /dev/fuse`) or your \
                 user lacks membership in the `fuse` group on distros that gate it."
            ),
        },
    }
}

#[cfg(target_os = "linux")]
fn check_cap_sys_admin_hint() -> CheckResult {
    let euid = unsafe { libc::geteuid() };
    let ok = euid == 0;
    let detail = if ok {
        "running as root (CAP_SYS_ADMIN available)".to_string()
    } else {
        format!(
            "running as uid {euid} — passthrough negotiation requires CAP_SYS_ADMIN on the \
             FUSE daemon's `/dev/fuse` fd.  The agent-harbor daemon is launched via \
             `sudo systemd-run` in `scripts/start-ah-fs-snapshots-daemon.sh`, so it \
             holds CAP_SYS_ADMIN regardless of who invokes the script.  This CLI check \
             is informational only; the real verdict is in the daemon's startup log."
        )
    };
    CheckResult {
        label: "CAP_SYS_ADMIN",
        ok: true, // informational
        detail,
    }
}

/// `ah system enable-extensions`: enable the FSKit extension for this user
/// and check that it took (specs/Packaging.md PKG-AREQ8 item 2, as corrected
/// by P8-2). Every step that does not take is an error naming it, so the
/// command exits non-zero and a deploy check can report it (PKG-AREQ8 items 4
/// and 6, BPP-M4 (i)).
async fn enable_extensions() -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        use agentharborfs::modes::fskit_enablement::{
            DEFAULT_ACTIVATION_POLL, DEFAULT_ACTIVATION_WAIT, SystemFskitHost,
        };
        use anyhow::Context;

        if !agentharborfs::modes::is_macos_15_4_or_later() {
            println!("FSKit extensions require macOS 15.4 or later. Skipping.");
            return Ok(());
        }
        // The step polls with blocking sleeps for up to
        // DEFAULT_ACTIVATION_WAIT, so it runs off the async executor.
        tokio::task::spawn_blocking(|| {
            let mut host = SystemFskitHost::for_current_user().context(
                "FSKit extension not enabled: cannot locate the enabled-modules setting",
            )?;
            enable_fskit_with(&mut host, DEFAULT_ACTIVATION_WAIT, DEFAULT_ACTIVATION_POLL)
        })
        .await
        .context("the FSKit enablement task did not complete")?
    }

    #[cfg(not(target_os = "macos"))]
    {
        println!("No platform extensions to enable on this OS.");
        Ok(())
    }
}

/// The enablement and its report over any `FskitHost`, so the exit status
/// is tested without touching the user's FSKit state. An `Err` is a non-zero
/// exit. macOS-only: agentharborfs is a macOS dependency of this crate (the
/// decisions themselves are tested on every platform in
/// agentharborfs::modes::fskit_enablement).
#[cfg(target_os = "macos")]
fn enable_fskit_with<H: agentharborfs::modes::fskit_enablement::FskitHost>(
    host: &mut H,
    wait: std::time::Duration,
    poll: std::time::Duration,
) -> Result<()> {
    use agentharborfs::modes::fskit_enablement::{FSKIT_EXTENSION_ID, enable_and_verify};
    let report = enable_and_verify(host, FSKIT_EXTENSION_ID, wait, poll, &mut |line| {
        println!("{line}")
    })?;
    println!(
        "FSKit extension {} and active.",
        if report.newly_enabled {
            "enabled"
        } else {
            "already enabled"
        }
    );
    Ok(())
}

#[cfg(target_os = "macos")]
async fn create_fskit_image(
    path: PathBuf,
    capacity_mb: u32,
    backstore: FskitBackstoreArg,
) -> Result<()> {
    use agentharborfs::hdiutil::{
        FskitBackstore, create_backing_image_for_backstore, write_fskit_inmemory_marker,
    };

    let kind = match backstore {
        FskitBackstoreArg::Default => FskitBackstore::Default,
        FskitBackstoreArg::InMemory => FskitBackstore::InMemory,
    };

    if path.exists() {
        // Idempotent: if the image is already there, just (re)write the marker
        // when an InMemory image is requested. Resizing an existing sparse
        // file is not in scope for this command — callers that change the
        // requested capacity should remove the file first.
        if matches!(kind, FskitBackstore::InMemory) {
            write_fskit_inmemory_marker(&path).await.map_err(|e| anyhow::anyhow!("{e}"))?;
            println!(
                "FSKit image already exists at {}; refreshed InMemory marker.",
                path.display()
            );
        } else {
            println!(
                "FSKit image already exists at {}; nothing to do (default backstore).",
                path.display()
            );
        }
        return Ok(());
    }

    create_backing_image_for_backstore(&path, capacity_mb, kind)
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?;

    let size_label = if capacity_mb >= 1024 && capacity_mb.is_multiple_of(1024) {
        format!("{}GB", capacity_mb / 1024)
    } else {
        format!("{}MB", capacity_mb)
    };
    let backstore_label = match kind {
        FskitBackstore::Default => "default",
        FskitBackstore::InMemory => "in-memory (marker written)",
    };
    println!(
        "Created {size_label} sparse FSKit backing image at {} [{backstore_label}].",
        path.display()
    );
    Ok(())
}

#[cfg(not(target_os = "macos"))]
async fn create_fskit_image(
    _path: PathBuf,
    _capacity_mb: u32,
    _backstore: FskitBackstoreArg,
) -> Result<()> {
    anyhow::bail!("create-fskit-image is only available on macOS")
}

/// Filesystem type expected by `mount -F`. Mirrors `FSKIT_FS_TYPE` in
/// `crates/agentharborfs/src/modes/fskit.rs` and `FSShortName` in the extension
/// `Info.plist`.
#[cfg(target_os = "macos")]
const FSKIT_FS_TYPE: &str = "AgentHarborFS";

#[cfg(target_os = "macos")]
async fn mount_fskit_image(
    image: PathBuf,
    mount_point: PathBuf,
    device_file: Option<PathBuf>,
) -> Result<()> {
    use agentharborfs::hdiutil::{attach_raw_device, detach_device};

    if !image.exists() {
        anyhow::bail!("FSKit backing image not found: {}", image.display());
    }

    // Idempotency: if the mount point is already mounted, nothing to do.
    if is_mount_point_mounted(&mount_point).await? {
        println!("FSKit volume already mounted at {}", mount_point.display());
        return Ok(());
    }

    std::fs::create_dir_all(&mount_point).map_err(|e| {
        anyhow::anyhow!(
            "Failed to create mount point {}: {}",
            mount_point.display(),
            e
        )
    })?;

    let device = attach_raw_device(&image)
        .await
        .map_err(|e| anyhow::anyhow!("hdiutil attach failed: {e}"))?;
    println!("Attached {} as {}", image.display(), device);

    if let Some(path) = device_file.as_ref() {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        std::fs::write(path, format!("{device}\n")).map_err(|e| {
            anyhow::anyhow!("Failed to write device file {}: {}", path.display(), e)
        })?;
    }

    if let Err(e) = run_mount_with_retry(&device, &mount_point).await {
        // Mount failed — clean up the attach so the next run starts clean.
        let _ = detach_device(&device).await;
        if let Some(path) = device_file.as_ref() {
            let _ = std::fs::remove_file(path);
        }
        return Err(e);
    }

    println!("Mounted {} via FSKit at {}", device, mount_point.display());
    Ok(())
}

#[cfg(not(target_os = "macos"))]
async fn mount_fskit_image(
    _image: PathBuf,
    _mount_point: PathBuf,
    _device_file: Option<PathBuf>,
) -> Result<()> {
    anyhow::bail!("mount-fskit-image is only available on macOS")
}

#[cfg(target_os = "macos")]
async fn unmount_fskit(
    mount_point: PathBuf,
    device_file: Option<PathBuf>,
    remove_image: Option<PathBuf>,
) -> Result<()> {
    use agentharborfs::hdiutil::detach_device;

    // 1. Unmount CLEANLY if mounted. Never force-unmount an FSKit mount: a
    //    forced unmount (`umount -f` / `diskutil unmount force`) does not tear
    //    down the FileProvider-backed volume — it leaves a zombie that stays
    //    registered in livefsd (blocking the next mount at this path with
    //    LiveFS error 516) and keeps the device pinned. A clean umount removes
    //    the registration and releases the device.
    if is_mount_point_mounted(&mount_point).await? {
        if run_umount(&mount_point).await {
            println!("Unmounted {}", mount_point.display());
        } else {
            eprintln!(
                "WARNING: clean unmount of {} failed; refusing to force-unmount \
                 (would leave a zombie livefsd registration). A fskitd reset may \
                 be required.",
                mount_point.display()
            );
        }
    } else {
        println!("Mount point {} was not mounted", mount_point.display());
    }

    // 2. Detach the block device, if known.
    if let Some(path) = device_file.as_ref() {
        if path.exists() {
            let device = std::fs::read_to_string(path)
                .map_err(|e| {
                    anyhow::anyhow!("Failed to read device file {}: {}", path.display(), e)
                })?
                .trim()
                .to_string();
            if !device.is_empty() {
                if let Err(e) = detach_device(&device).await {
                    eprintln!("WARNING: Failed to detach {device}: {e}");
                } else {
                    println!("Detached {device}");
                }
            }
            let _ = std::fs::remove_file(path);
        }
    }

    // 3. Optionally delete the backing image.
    if let Some(image) = remove_image.as_ref() {
        match std::fs::remove_file(image) {
            Ok(()) => println!("Removed backing image {}", image.display()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => eprintln!("WARNING: Failed to remove {}: {}", image.display(), e),
        }
    }

    // 4. Clean up the (now-empty) mount point directory.
    let _ = std::fs::remove_dir(&mount_point);

    Ok(())
}

#[cfg(not(target_os = "macos"))]
async fn unmount_fskit(
    _mount_point: PathBuf,
    _device_file: Option<PathBuf>,
    _remove_image: Option<PathBuf>,
) -> Result<()> {
    anyhow::bail!("unmount-fskit is only available on macOS")
}

#[cfg(target_os = "macos")]
async fn configure_fskit_backstore(
    mount_point: PathBuf,
    capacity_mb: u64,
    block_size: u64,
) -> Result<()> {
    use tokio::process::Command;

    let capacity_bytes = capacity_mb
        .checked_mul(1024 * 1024)
        .ok_or_else(|| anyhow::anyhow!("capacity-mb overflow"))?;
    let mut payload = serde_json::json!({
        "capacity": capacity_bytes,
        "block_size": block_size,
    });
    if let Ok(backing_dir) = std::env::var(ENV_AGENTHARBORFS_BUMP_BACKING_DIR) {
        if !backing_dir.is_empty() {
            payload["backing_dir"] = serde_json::Value::String(backing_dir);
        }
    }
    let json = payload.to_string();

    let output = Command::new("xattr")
        .arg("-w")
        .arg("user.afs.backstore")
        .arg(&json)
        .arg(mount_point.as_os_str())
        .output()
        .await
        .map_err(|e| anyhow::anyhow!("Failed to run xattr: {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!(
            "xattr -w user.afs.backstore failed (exit {}): {}",
            output.status.code().unwrap_or(-1),
            stderr.trim()
        );
    }
    println!(
        "Configured BumpAllocator backstore on {} ({} bytes, block_size={})",
        mount_point.display(),
        capacity_bytes,
        block_size
    );
    Ok(())
}

#[cfg(not(target_os = "macos"))]
async fn configure_fskit_backstore(
    _mount_point: PathBuf,
    _capacity_mb: u64,
    _block_size: u64,
) -> Result<()> {
    anyhow::bail!("configure-fskit-backstore is only available on macOS")
}

#[cfg(target_os = "macos")]
async fn is_mount_point_mounted(mount_point: &std::path::Path) -> Result<bool> {
    use tokio::process::Command;

    let output = Command::new("mount")
        .output()
        .await
        .map_err(|e| anyhow::anyhow!("Failed to run mount: {e}"))?;
    if !output.status.success() {
        anyhow::bail!("mount(8) returned non-zero exit");
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let target = mount_point.to_string_lossy();
    let canonical = std::fs::canonicalize(mount_point)
        .ok()
        .map(|p| p.to_string_lossy().into_owned());
    Ok(stdout.lines().any(|line| {
        line.contains(target.as_ref())
            || canonical.as_ref().map(|c| line.contains(c.as_str())).unwrap_or(false)
    }))
}

/// Run `mount -F -t AgentHarborFS <device> <mount_point>`. On first failure
/// (e.g. stale `fskit_agent` extension cache after a fresh deploy), send
/// `SIGHUP` to `fskit_agent` and retry once before propagating the error.
#[cfg(target_os = "macos")]
async fn run_mount_with_retry(device: &str, mount_point: &std::path::Path) -> Result<()> {
    use tokio::process::Command;
    use tokio::time::{Duration, sleep};

    async fn attempt(device: &str, mount_point: &std::path::Path) -> bool {
        let output = Command::new("mount")
            .args(["-F", "-t", FSKIT_FS_TYPE, device])
            .arg(mount_point)
            .output()
            .await;
        // mount -F can succeed even with non-zero exit and stderr noise; the
        // real test is `mount(8)` showing the volume afterwards.
        let _ = output;
        // Give the kernel/fskitd a moment to update the mount table.
        sleep(Duration::from_millis(500)).await;
        is_mount_point_mounted(mount_point).await.unwrap_or(false)
    }

    if attempt(device, mount_point).await {
        return Ok(());
    }

    // First attempt failed — this often happens right after deploying a new
    // extension when fskit_agent still has a stale extension cache. SIGHUP
    // forces it to re-discover the extension; then we retry once.
    eprintln!("mount -F failed on first attempt; refreshing fskit_agent and retrying...");
    if let Ok(output) = Command::new("pgrep").arg("fskit_agent").output().await {
        if let Some(pid) = String::from_utf8_lossy(&output.stdout).split_whitespace().next() {
            let _ = Command::new("kill").args(["-HUP", pid]).output().await;
            sleep(Duration::from_secs(2)).await;
        }
    }

    if attempt(device, mount_point).await {
        return Ok(());
    }

    anyhow::bail!(
        "Failed to mount {} at {} via FSKit (after fskit_agent SIGHUP retry). \
         Check `log show --predicate 'subsystem == \"com.agentharbor.AgentHarborFS\"' --last 1m`.",
        device,
        mount_point.display()
    )
}

/// Run a CLEAN `umount` (never `-f`). Forcing does not tear down a
/// FileProvider-backed FSKit volume; it leaves a zombie livefsd registration.
#[cfg(target_os = "macos")]
async fn run_umount(mount_point: &std::path::Path) -> bool {
    use tokio::process::Command;

    Command::new("umount")
        .arg(mount_point)
        .output()
        .await
        .map(|o| o.status.success())
        .unwrap_or(false)
}

// The only test here is non-macOS (reset-fskitd is macOS-only, so the
// unsupported-platform assertion only applies off-macOS); gate the whole module
// so macOS builds don't trip `-D warnings` on the then-unused helper + imports.
#[cfg(all(test, not(target_os = "macos")))]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn write_test_log(test_name: &str, body: &str) -> PathBuf {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock before UNIX_EPOCH")
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "ah-test-system-{test_name}-{}-{now}.log",
            std::process::id()
        ));
        std::fs::write(&path, body).expect("write test log");
        path
    }

    #[cfg(not(target_os = "macos"))]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn reset_fskitd_reports_unsupported_platform() {
        let _log_path = write_test_log(
            "reset-fskitd-unsupported-platform",
            "verifies reset-fskitd does not require the macOS daemon client on non-macOS builds\n",
        );

        let error = reset_fskitd(false)
            .await
            .expect_err("non-macOS reset-fskitd should report unsupported platform");

        assert!(
            error.to_string().contains("only supported on macOS"),
            "unsupported-platform error should be explicit: {error}"
        );
    }
}

// Runs on macOS only (agentharborfs is a macOS dependency of ah-cli); the
// decisions it relies on are tested on every platform in agentharborfs.
#[cfg(all(test, target_os = "macos"))]
mod enable_extensions_tests {
    //! The exit status of `ah system enable-extensions`.
    //!
    //! Why a fake host (each mock must be justified): the real commands
    //! (`plutil`, `pgrep`, `kill -HUP`, `pluginkit`) exist only on macOS and
    //! change the user's FSKit state. This host returns the `pluginkit -m`
    //! output of a registered-but-disabled module, the case the command used
    //! to report with exit status zero. The decisions themselves are tested
    //! in agentharborfs::modes::fskit_enablement; the real run is the fleet
    //! post-deploy check on a Mac (BPP-M4 Verification).
    use super::*;
    use agentharborfs::modes::fskit_enablement::{FSKIT_EXTENSION_ID, FskitHost};
    use std::io;
    use std::time::Duration;

    struct Host {
        pluginkit: String,
    }

    impl FskitHost for Host {
        fn read_enabled_modules(&mut self) -> io::Result<Option<Vec<String>>> {
            Ok(Some(vec![FSKIT_EXTENSION_ID.to_string()]))
        }
        fn add_enabled_module(&mut self, _: &str, _: bool) -> io::Result<()> {
            Ok(())
        }
        fn user_id(&self) -> u32 {
            501
        }
        fn fskit_agent_pids(&mut self) -> io::Result<Vec<i32>> {
            Ok(vec![412])
        }
        fn signal_reload(&mut self, _: i32) -> io::Result<()> {
            Ok(())
        }
        fn list_fskit_modules(&mut self) -> io::Result<String> {
            Ok(self.pluginkit.clone())
        }
        fn sleep(&mut self, _: Duration) {}
    }

    #[test]
    fn enable_extensions_fails_when_the_module_is_disabled() {
        let mut host = Host {
            pluginkit: format!("-    {FSKIT_EXTENSION_ID}(1.0)\n"),
        };
        let error = enable_fskit_with(
            &mut host,
            Duration::from_secs(1),
            Duration::from_millis(500),
        )
        .expect_err("a disabled module must be a non-zero exit");
        assert!(
            error.to_string().starts_with("FSKit extension not enabled: "),
            "{error}"
        );
    }

    #[test]
    fn enable_extensions_succeeds_when_the_module_is_enabled() {
        let mut host = Host {
            pluginkit: format!("+    {FSKIT_EXTENSION_ID}(1.0)\n"),
        };
        enable_fskit_with(
            &mut host,
            Duration::from_secs(1),
            Duration::from_millis(500),
        )
        .expect("an elected module is enabled");
    }
}
