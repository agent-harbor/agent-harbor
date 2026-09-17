// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#[cfg(any(target_os = "linux", target_os = "macos"))]
use ah_fs_snapshots_daemon::client::AgentHarborFsFuseStatusData;
use anyhow::Result;
// `Context::with_context` is only called from the FUSE-daemon path, which
// itself is `#[cfg(any(target_os = "macos", target_os = "linux"))]`.
#[cfg(any(target_os = "macos", target_os = "linux"))]
use anyhow::Context;
use clap::{Parser, Subcommand};
use fs_snapshots_test_harness::agentharborfs::{self, Transport};
#[cfg(any(target_os = "macos", target_os = "linux"))]
use fs_snapshots_test_harness::assert_interpose_shim_exists;
use fs_snapshots_test_harness::{assert_driver_exists, scenarios};
#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::env;
#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::fs;
use tracing::info;

#[cfg(any(target_os = "linux", target_os = "macos"))]
use fs_snapshots_test_harness::agentharborfs::{BackstoreSpec, FuseHarness};

#[derive(Parser, Debug)]
#[command(
    name = "fs-snapshots-harness-driver",
    about = "Launch scenarios that exercise filesystem snapshot providers via an external process."
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Verify that the AgentHarborFS interpose shim can be located and (on macOS)
    /// arranged for loading via DYLD_INSERT_LIBRARIES.
    ShimSmoke,
    /// Exercise the Git snapshot provider end-to-end (provider detection,
    /// workspace preparation, snapshot creation, readonly mount, branch).
    GitSnapshot,
    /// Exercise the Btrfs snapshot provider using an external process.
    #[cfg(feature = "btrfs")]
    BtrfsSnapshot,
    /// Exercise the ZFS snapshot provider using an external process (requires
    /// root privileges and ZFS tooling to be installed).
    #[cfg(feature = "zfs")]
    ZfsSnapshot,
    /// Run the provider matrix – this is meant to be dispatched by the Rust
    /// test harness so each provider can run in its own child process.
    ProviderMatrix {
        #[arg(long)]
        provider: String,
    },
}

fn main() -> Result<()> {
    tracing_subscriber::fmt().with_writer(std::io::stdout).init();

    // Ensure the driver binary path is resolved (this also provides nicer error
    // messages if the crate is misbuilt).
    let _ = assert_driver_exists()?;

    let cli = Cli::parse();
    match cli.command {
        Command::ShimSmoke => run_shim_smoke()?,
        Command::GitSnapshot => scenarios::git_snapshot_scenario()?,
        #[cfg(feature = "btrfs")]
        Command::BtrfsSnapshot => scenarios::btrfs_snapshot_scenario()?,
        #[cfg(feature = "zfs")]
        Command::ZfsSnapshot => scenarios::zfs_snapshot_scenario()?,
        Command::ProviderMatrix { provider } => run_provider_matrix(provider)?,
    };

    Ok(())
}

#[cfg(target_os = "macos")]
const PRELOAD_ENV: &str = "DYLD_INSERT_LIBRARIES";
#[cfg(target_os = "linux")]
const PRELOAD_ENV: &str = "LD_PRELOAD";
#[cfg(any(target_os = "macos", target_os = "linux"))]
const ENV_INTERPOSE_PRELOADED: &str = "AGENTHARBORFS_INTERPOSE_PRELOADED";

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn run_shim_smoke() -> Result<()> {
    let shim_path = assert_interpose_shim_exists()?;
    env::set_var(PRELOAD_ENV, &shim_path);

    info!(path = %shim_path.display(), "shim located");
    Ok(())
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn run_shim_smoke() -> Result<()> {
    info!("shim smoke test unsupported on this platform");
    Ok(())
}

fn run_provider_matrix(provider: String) -> Result<()> {
    let provider = provider.to_lowercase();

    if provider == "agentharborfs" {
        match provider_matrix_transport() {
            Transport::Interpose => {
                #[cfg(any(target_os = "macos", target_os = "linux"))]
                {
                    env::set_var(agentharborfs::ENV_TRANSPORT, "interpose");

                    // Check if the interpose shim is already configured by the test harness.
                    // When launched from the test with the preload env var already set,
                    // the shim is active and AGENTHARBORFS_INTERPOSE_SOCKET should be configured.
                    // In that case, skip the redundant setup to avoid creating directories
                    // outside the workspace (which would fail due to path restrictions).
                    let already_configured = env::var("AGENTHARBORFS_INTERPOSE_SOCKET").is_ok()
                        && env::var(PRELOAD_ENV).is_ok();

                    if already_configured {
                        info!(
                            socket = ?env::var("AGENTHARBORFS_INTERPOSE_SOCKET").ok(),
                            "AgentHarborFS interpose shim already configured by test harness, skipping driver setup"
                        );
                        env::set_var("AH_ENABLE_AGENTHARBORFS_PROVIDER", "1");
                    } else {
                        let shim_path = assert_interpose_shim_exists()?;
                        env::set_var(PRELOAD_ENV, &shim_path);
                        env::set_var("AH_ENABLE_AGENTHARBORFS_PROVIDER", "1");
                        // Create a socket directory hint for the harness to use when mounting.
                        // IMPORTANT: We use a separate HINT env var instead of AGENTHARBORFS_INTERPOSE_SOCKET
                        // because setting AGENTHARBORFS_INTERPOSE_SOCKET would activate the interpose shim
                        // (via the preload env var) before the daemon is ready, causing broken pipe errors.
                        // The harness will set AGENTHARBORFS_INTERPOSE_SOCKET after the daemon is confirmed ready.
                        let socket_dir = env::temp_dir()
                            .join(format!("agentharborfs-driver-{}", std::process::id()));
                        fs::create_dir_all(&socket_dir)?;
                        let socket_path = socket_dir.join("agentharborfs.sock");
                        let _ = fs::remove_file(&socket_path);
                        env::set_var("AGENTHARBORFS_INTERPOSE_SOCKET_HINT", &socket_path);
                        // Note: AGENTHARBORFS_INTERPOSE_EXE is NOT set here intentionally.
                        // The harness will set it after the daemon is ready. Setting it now
                        // (combined with AGENTHARBORFS_INTERPOSE_SOCKET) would prematurely activate the shim.
                        info!(path = %shim_path.display(), "AgentHarborFS interpose shim configured for matrix run");
                        info!(flag = ?env::var("AH_ENABLE_AGENTHARBORFS_PROVIDER").ok(), "AgentHarborFS provider opt-in flag set");
                        info!(socket_hint = %socket_path.display(), "AgentHarborFS socket hint set (not AGENTHARBORFS_INTERPOSE_SOCKET)");
                    }
                }

                #[cfg(not(any(target_os = "macos", target_os = "linux")))]
                {
                    info!("AgentHarborFS interpose transport unavailable on this platform");
                    return Ok(());
                }
            }
            Transport::Fuse => {
                #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
                {
                    #[cfg(any(target_os = "linux", target_os = "macos"))]
                    run_agentharborfs_fuse_matrix()?;

                    #[cfg(target_os = "windows")]
                    {
                        scenarios::provider_matrix("agentharborfs")?;
                    }

                    return Ok(());
                }

                #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
                {
                    info!("AgentHarborFS FUSE transport unavailable on this platform");
                    return Ok(());
                }
            }
            Transport::FSKit => {
                #[cfg(target_os = "macos")]
                {
                    // FSKit transport doesn't use a daemon or backstore matrix.
                    // Just enable the provider and run the provider matrix directly.
                    if !agentharborfs::is_fskit_extension_active() {
                        info!("AgentHarborFS FSKit extension not active, skipping");
                        return Ok(());
                    }
                    std::env::set_var("AH_ENABLE_AGENTHARBORFS_PROVIDER", "1");
                    std::env::set_var(agentharborfs::ENV_TRANSPORT, "fskit");
                    info!("Running provider matrix with FSKit transport");
                }

                #[cfg(not(target_os = "macos"))]
                {
                    info!("AgentHarborFS FSKit transport unavailable on this platform");
                    return Ok(());
                }
            }
            Transport::WinFsp => {
                #[cfg(target_os = "windows")]
                {
                    std::env::set_var("AH_ENABLE_AGENTHARBORFS_PROVIDER", "1");
                    std::env::set_var(agentharborfs::ENV_TRANSPORT, "winfsp");
                    info!("Running provider matrix with WinFSP transport");
                }

                #[cfg(not(target_os = "windows"))]
                {
                    info!("AgentHarborFS WinFSP transport unavailable on this platform");
                    return Ok(());
                }
            }
        }
    }

    scenarios::provider_matrix(&provider)
}

fn provider_matrix_transport() -> Transport {
    provider_matrix_transport_from_context(
        agentharborfs::requested_transport(),
        std::env::var_os(agentharborfs::ENV_TRANSPORT).is_some(),
        interpose_socket_configured(),
        preload_configured(),
        interpose_preloaded_marker_configured(),
    )
}

fn provider_matrix_transport_from_context(
    requested: Transport,
    explicit_transport: bool,
    interpose_socket_configured: bool,
    preload_configured: bool,
    preloaded_marker_configured: bool,
) -> Transport {
    if !explicit_transport
        && matches!(requested, Transport::FSKit)
        && interpose_socket_configured
        && (preload_configured || preloaded_marker_configured)
    {
        info!(
            requested = requested.name(),
            "preserving active AgentHarborFS interpose context for provider matrix"
        );
        Transport::Interpose
    } else {
        requested
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn interpose_socket_configured() -> bool {
    std::env::var_os("AGENTHARBORFS_INTERPOSE_SOCKET").is_some()
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn interpose_socket_configured() -> bool {
    false
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn preload_configured() -> bool {
    std::env::var_os(PRELOAD_ENV).is_some()
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn preload_configured() -> bool {
    false
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn interpose_preloaded_marker_configured() -> bool {
    std::env::var_os(ENV_INTERPOSE_PRELOADED).is_some()
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn interpose_preloaded_marker_configured() -> bool {
    false
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn run_agentharborfs_fuse_matrix() -> Result<()> {
    use tracing::error;

    let harness = match FuseHarness::new() {
        Ok(harness) => harness,
        Err(err) => {
            error!(
                "AgentHarborFS FUSE matrix harness creation failed: {:#}",
                err
            );
            anyhow::bail!("Failed to create AgentHarborFS FUSE harness: {:#}", err);
        }
    };

    let daemon_guard = harness
        .ensure_daemon_running()
        .with_context(|| "failed to start AgentHarborFS FUSE daemon for provider matrix")?;
    if !daemon_guard.log_path().as_os_str().is_empty() {
        info!(
            socket = %harness.socket_path().display(),
            log = %daemon_guard.log_path().display(),
            "AgentHarborFS FUSE daemon started for provider matrix"
        );
    }

    let specs = agentharborfs::parse_backstore_matrix();
    if specs.is_empty() {
        info!("No AgentHarborFS backstores configured; skipping FUSE matrix");
        return Ok(());
    }

    std::env::set_var(agentharborfs::ENV_TRANSPORT, "fuse");
    // Enable the AgentHarborFS provider (required for capability scoring on macOS).
    std::env::set_var("AH_ENABLE_AGENTHARBORFS_PROVIDER", "1");
    std::env::set_var(
        "AH_FS_SNAPSHOTS_DAEMON_SOCKET",
        harness.socket_path().to_string_lossy().to_string(),
    );

    // Track mount failures to report at the end
    let mut mount_failures: Vec<(String, String, Option<std::path::PathBuf>)> = Vec::new();
    let mut any_succeeded = false;

    for spec in &specs {
        std::env::set_var("AGENTHARBORFS_FUSE_BACKSTORE", spec.label());
        std::env::set_var(
            "AGENTHARBORFS_FUSE_MOUNT_POINT",
            harness.mount_point().to_string_lossy().to_string(),
        );
        std::env::set_var(
            "AGENTHARBORFS_FUSE_REPO_ROOT",
            harness.repo_root().to_string_lossy().to_string(),
        );

        let status = match harness.ensure_mounted(spec) {
            Ok(status) => status,
            Err(err) => {
                // Write detailed failure info to a log file for later inspection
                let log_path = write_mount_failure_log(spec.label(), &err);
                let error_summary = format!("{:#}", err);

                error!(
                    backstore = spec.label(),
                    error = %error_summary,
                    log_file = ?log_path,
                    "AgentHarborFS FUSE mount failed"
                );

                // Log the full error details so they're captured in test output
                info!(
                    "=== AgentHarborFS FUSE mount failure for backstore '{}' ===\n{:#}\n{}=== End mount failure details ===",
                    spec.label(),
                    err,
                    log_path
                        .as_ref()
                        .map(|p| format!("Full failure log written to: {}\n", p.display()))
                        .unwrap_or_default()
                );

                mount_failures.push((spec.label().to_string(), error_summary, log_path));
                continue;
            }
        };
        log_fuse_status(spec, &status);

        scenarios::provider_matrix("agentharborfs")?;
        any_succeeded = true;
    }

    // Report summary of failures
    if !mount_failures.is_empty() {
        use tracing::warn;

        let mut summary = String::from("\n=== AgentHarborFS FUSE Mount Failure Summary ===\n");
        summary.push_str(&format!(
            "Failed to mount {} of {} backstores:\n",
            mount_failures.len(),
            specs.len()
        ));
        for (label, error, log_path) in &mount_failures {
            summary.push_str(&format!(
                "  - {}: {}\n",
                label,
                error.lines().next().unwrap_or("unknown error")
            ));
            if let Some(path) = log_path {
                summary.push_str(&format!("    Log: {}\n", path.display()));
            }
        }
        summary.push_str("===========================================\n");

        warn!("{}", summary);

        // If no backstore succeeded, fail the matrix run
        if !any_succeeded {
            anyhow::bail!(
                "AgentHarborFS FUSE matrix failed: all {} backstores failed to mount. \
                 Check the log files above for details.",
                mount_failures.len()
            );
        }
    }

    Ok(())
}

/// Write mount failure details to a log file in the target/tests directory.
/// Returns the path to the log file if successfully written.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn write_mount_failure_log(backstore: &str, error: &anyhow::Error) -> Option<std::path::PathBuf> {
    use std::io::Write;

    // Try to create log directory under target/tests
    let log_dir = std::path::Path::new("target/tests/agentharborfs-fuse-failures");
    if std::fs::create_dir_all(log_dir).is_err() {
        return None;
    }

    let timestamp = chrono::Utc::now().format("%Y%m%d-%H%M%S");
    let log_filename = format!("mount-failure-{}-{}.log", backstore, timestamp);
    let log_path = log_dir.join(&log_filename);

    let mut file = match std::fs::File::create(&log_path) {
        Ok(f) => f,
        Err(_) => return None,
    };

    let _ = writeln!(file, "AgentHarborFS FUSE Mount Failure Log");
    let _ = writeln!(file, "==============================");
    let _ = writeln!(file, "Timestamp: {}", chrono::Utc::now().to_rfc3339());
    let _ = writeln!(file, "Backstore: {}", backstore);
    let _ = writeln!(file);
    let _ = writeln!(file, "Error (with full chain):");
    let _ = writeln!(file, "{:#}", error);
    let _ = writeln!(file);
    let _ = writeln!(file, "Environment Variables:");
    for (key, value) in std::env::vars() {
        if key.starts_with("AGENTHARBORFS") || key.starts_with("AH_") || key.contains("FUSE") {
            let _ = writeln!(file, "  {}={}", key, value);
        }
    }

    Some(log_path)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn log_fuse_status(backstore: &BackstoreSpec, status: &AgentHarborFsFuseStatusData) {
    let mount_point = String::from_utf8_lossy(&status.mount_point);
    let log_path = String::from_utf8_lossy(&status.log_path);
    let runtime_dir = String::from_utf8_lossy(&status.runtime_dir);
    let last_error = if status.last_error.is_empty() {
        None
    } else {
        Some(String::from_utf8_lossy(&status.last_error).to_string())
    };

    info!(
        backstore = backstore.label(),
        pid = status.pid,
        restart_count = status.restart_count,
        mount_point = %mount_point,
        log_path = %log_path,
        runtime_dir = %runtime_dir,
        "AgentHarborFS FUSE status ready"
    );

    if let Some(err) = last_error {
        info!(
            backstore = backstore.label(),
            last_error = err,
            "AgentHarborFS daemon reported last_error"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_matrix_transport_preserves_active_interpose_context_when_default_is_fskit() {
        assert_eq!(
            provider_matrix_transport_from_context(Transport::FSKit, false, true, true, false),
            Transport::Interpose
        );
    }

    #[test]
    fn provider_matrix_transport_preserves_interpose_when_preload_env_is_hidden() {
        assert_eq!(
            provider_matrix_transport_from_context(Transport::FSKit, false, true, false, true),
            Transport::Interpose
        );
    }

    #[test]
    fn provider_matrix_transport_respects_explicit_fskit_request() {
        assert_eq!(
            provider_matrix_transport_from_context(Transport::FSKit, true, true, true, true),
            Transport::FSKit
        );
    }

    #[test]
    fn provider_matrix_transport_uses_requested_transport_without_interpose_context() {
        assert_eq!(
            provider_matrix_transport_from_context(Transport::FSKit, false, false, true, true),
            Transport::FSKit
        );
        assert_eq!(
            provider_matrix_transport_from_context(Transport::Fuse, false, true, true, true),
            Transport::Fuse
        );
    }
}
