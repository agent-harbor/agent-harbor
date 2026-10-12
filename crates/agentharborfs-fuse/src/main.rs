// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AgentHarborFS FUSE Binary
//!
//! Standalone FUSE filesystem host for mounting AgentHarborFS workspaces.
//! This binary is distributed in the `agent-harbor-fs` package.
//!
//! # Usage
//!
//! ```bash
//! # Mount an AgentHarborFS workspace
//! agentharborfs-fuse /path/to/mountpoint
//!
//! # Mount with configuration file
//! agentharborfs-fuse /path/to/mountpoint --config config.json
//!
//! # Mount with specific options
//! agentharborfs-fuse /path/to/mountpoint --allow-other --auto-unmount
//!
//! # Show version
//! agentharborfs-fuse --version
//! ```
//!
//! # Configuration
//!
//! Configuration can be provided via JSON file (--config) or environment variables.
//! See the AgentHarborFS documentation for available configuration options.

use agentharborfs_core::FsConfig;
use agentharborfs_core::session_backstore::{self, SessionBackstore};
#[cfg(any(target_os = "linux", all(target_os = "macos", feature = "fuse")))]
use agentharborfs_fuse_host::AgentHarborFsFuse;
use anyhow::Result;
use anyhow::anyhow;
use clap::Parser;
use std::fs;
use std::path::{Path, PathBuf};
use tracing::info;
#[cfg(not(any(target_os = "linux", all(target_os = "macos", feature = "fuse"))))]
use tracing::warn;

/// AgentHarborFS FUSE filesystem host
///
/// Mounts AgentHarborFS workspaces as native filesystems using FUSE (Linux)
/// or macFUSE (macOS). This binary is part of the agent-harbor-fs package.
#[derive(Parser)]
#[command(name = "agentharborfs-fuse")]
#[command(author, version, about, long_about = None)]
struct Args {
    /// Mount point for the filesystem
    mount_point: PathBuf,

    /// Configuration file (JSON)
    #[arg(short, long)]
    config: Option<PathBuf>,

    /// Allow other users to access the filesystem
    #[arg(long)]
    allow_other: bool,

    /// Allow root to access the filesystem
    #[arg(long)]
    allow_root: bool,

    /// Auto unmount on process exit
    #[arg(long)]
    auto_unmount: bool,

    /// Enable FUSE writeback cache (kernel buffers writes until fsync/close).
    #[arg(long)]
    writeback_cache: bool,

    /// Overlay materialization mode for branch creation.
    ///
    /// - lazy: (default) Files remain in lower until first write. O(1) branch creation.
    /// - eager: Copy all files to upper at branch creation; uses reflink
    ///   when the backstore filesystem supports it, byte-copy otherwise.
    ///
    /// `clone-eager` is accepted as a deprecated alias for `eager`.
    ///
    /// See AgentHarborFS.md for detailed semantics.
    #[arg(long, value_parser = parse_materialization_mode, default_value = "lazy")]
    overlay_materialization: agentharborfs_core::MaterializationMode,

    /// Workspace root used to derive defaults when `--config` is not supplied.
    #[arg(long)]
    workspace_root: Option<PathBuf>,

    /// Backstore mode override (no-`--config` path).  Default: `hostfs`.
    #[arg(long, value_parser = ["hostfs", "in-memory"])]
    backstore: Option<String>,

    /// Backstore root override (no-`--config` path, `--backstore=hostfs`).
    /// Used verbatim, unleased and never removed. Without it the host
    /// allocates a leased session backstore of its own under the
    /// workspace's backstore base, sweeps that base first, and removes its
    /// backstore on clean exit (`specs/AgentHarborFS/AgentHarborFS-Backing-Storage-Lifecycle.md` § 7).
    #[arg(long)]
    backstore_root: Option<PathBuf>,

    /// Ownership lease of `--backstore-root` (an
    /// `agentharborfs_core::session_backstore` lease file) created by the
    /// process that supervises this host. The host attaches to it before
    /// touching the backstore and holds it for its whole life, and refuses
    /// to start if it cannot.
    #[arg(long, requires = "backstore_root")]
    backstore_lease: Option<PathBuf>,

    /// Overlay mode override (default: `auto`).
    #[arg(long, value_parser = ["auto", "disabled"])]
    overlay: Option<String>,

    /// Overlay lower-root override (default: workspace root).
    #[arg(long)]
    overlay_lower_root: Option<PathBuf>,
}

/// Parse materialization mode from CLI string
fn parse_materialization_mode(s: &str) -> Result<agentharborfs_core::MaterializationMode, String> {
    use agentharborfs_core::MaterializationMode;
    match s.to_lowercase().as_str() {
        "lazy" => Ok(MaterializationMode::Lazy),
        "eager" | "clone-eager" | "cloneeager" | "clone_eager" => Ok(MaterializationMode::Eager),
        _ => Err(format!(
            "Invalid materialization mode '{}'. Expected one of: lazy, eager",
            s
        )),
    }
}

#[cfg(test)]
fn load_config_from_path(config_path: Option<PathBuf>) -> Result<FsConfig> {
    match config_path {
        Some(path) => {
            let content = fs::read_to_string(&path)?;
            Ok(serde_json::from_str(&content)?)
        }
        None => Ok(FsConfig::default()),
    }
}

/// Build FsConfig: deserialize from `--config` JSON when given, else
/// derive via `FsConfig::for_workspace` with per-flag overrides.
fn load_config(args: &Args) -> Result<(FsConfig, Option<SessionBackstore>)> {
    if let Some(ref path) = args.config {
        let content = fs::read_to_string(path)?;
        return Ok((serde_json::from_str(&content)?, None));
    }

    let workspace = match args.workspace_root.clone() {
        Some(p) => p,
        None => agentharborfs_core::workspace::detect_workspace_root(&std::env::current_dir()?)
            .ok_or_else(|| anyhow::anyhow!("cannot detect workspace root from CWD"))?,
    };

    let mut config = FsConfig::for_workspace(&workspace);
    let mut backstore_session = None;

    match args.backstore.as_deref().unwrap_or("hostfs") {
        "in-memory" => {
            config.backstore = agentharborfs_core::BackstoreMode::InMemory;
        }
        "hostfs" => {
            let root = match args.backstore_root.clone() {
                Some(root) => root,
                None => {
                    let session = allocate_host_backstore(&workspace)?;
                    let root = session.root().to_path_buf();
                    backstore_session = Some(session);
                    root
                }
            };
            fs::create_dir_all(&root)?;
            config.backstore = agentharborfs_core::BackstoreMode::HostFs {
                root,
                prefer_native_snapshots: true,
            };
        }
        other => anyhow::bail!("unknown --backstore mode: {other}"),
    }

    match args.overlay.as_deref().unwrap_or("auto") {
        "auto" => {
            if let Some(ref lower) = args.overlay_lower_root {
                config.overlay.lower_root = Some(lower.clone());
            }
        }
        "disabled" => {
            config.overlay.enabled = false;
            config.overlay.lower_root = None;
        }
        other => anyhow::bail!("unknown --overlay mode: {other}"),
    }

    config.overlay.materialization = args.overlay_materialization;

    // The synthesized directories (`/`, `/branches/`, each branch root) are
    // owned like the tree they overlay, so its owner can create files at a
    // branch root under the kernel's permission checks. (A supervisor that
    // passes `--config` sets the owner explicitly.)
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let overlaid = config.overlay.lower_root.clone().unwrap_or_else(|| workspace.clone());
        if let Ok(metadata) = fs::metadata(&overlaid) {
            config.security.default_uid = metadata.uid();
            config.security.default_gid = metadata.gid();
        }
    }

    Ok((config, backstore_session))
}

/// Sweep the workspace's backstore base for host sessions whose owner is
/// gone, then allocate this host's own leased session backstore there.
fn allocate_host_backstore(workspace: &Path) -> Result<SessionBackstore> {
    let (session, report) = session_backstore::allocate_host_session(workspace)
        .map_err(|err| anyhow!("allocating the host's session backstore: {err}"))?;
    info!(
        "agentharborfs-fuse: backstore sweep reclaimed {}, live {}, failed {}; session backstore {}",
        report.reclaimed.len(),
        report.live.len(),
        report.failed.len(),
        session.root().display()
    );
    Ok(session)
}

fn main() -> Result<()> {
    tracing_subscriber::fmt::init();

    let args = Args::parse();

    info!("Starting AgentHarborFS FUSE");
    info!("Mount point: {}", args.mount_point.display());

    // Attach to a supervisor-created backstore's lease BEFORE anything can
    // create or write under its root, and hold it for the whole run.
    let _backstore_lease = match (&args.backstore_lease, &args.backstore_root) {
        (Some(lease), Some(root)) => {
            Some(session_backstore::attach(lease, root).map_err(|err| {
                anyhow!(
                    "refusing to start: cannot attach to the backstore lease {}: {err}",
                    lease.display()
                )
            })?)
        }
        _ => None,
    };
    // Kept alive until the filesystem is unmounted; dropping it removes
    // this host's own session backstore (a killed host leaves it to the
    // next sweep).
    let (mut config, _backstore_session) = load_config(&args)?;

    // Apply writeback cache setting from CLI or environment
    if args.writeback_cache
        || std::env::var("AGENTHARBORFS_FUSE_WRITEBACK_CACHE")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false)
    {
        config.cache.writeback_cache = true;
    }

    // Apply overlay materialization mode from CLI
    config.overlay.materialization = args.overlay_materialization;
    info!(
        "Overlay materialization mode: {:?}",
        config.overlay.materialization
    );

    info!("Configuration loaded: {:?}", config);

    #[cfg(any(target_os = "linux", all(target_os = "macos", feature = "fuse")))]
    {
        let filesystem = AgentHarborFsFuse::new(config.clone())?;
        let notifier_reg = filesystem.notifier_registration();

        let mut mount_options = vec![
            fuser::MountOption::FSName("agentharborfs".to_string()),
            fuser::MountOption::Subtype("agentharborfs".to_string()),
            fuser::MountOption::Suid,
        ];

        let use_default_permissions =
            config.security.root_bypass_permissions || !config.security.enforce_posix_permissions;
        if use_default_permissions {
            info!(
                "Enabling kernel default_permissions (root_bypass_permissions={})",
                config.security.root_bypass_permissions
            );
            mount_options.push(fuser::MountOption::DefaultPermissions);
        } else {
            info!(
                "Disabling kernel default_permissions because root_bypass_permissions=false; AgentHarborFS core will enforce permissions"
            );
        }

        info!(
            "Cache policy: attr={}ms entry={}ms negative={}ms readdir_plus={} auto_cache={} writeback_cache={}",
            config.cache.attr_ttl_ms,
            config.cache.entry_ttl_ms,
            config.cache.negative_ttl_ms,
            config.cache.enable_readdir_plus,
            config.cache.auto_cache,
            config.cache.writeback_cache
        );

        if args.allow_other {
            mount_options.push(fuser::MountOption::AllowOther);
        }

        if args.allow_root {
            mount_options.push(fuser::MountOption::AllowRoot);
        }

        if args.auto_unmount {
            mount_options.push(fuser::MountOption::AutoUnmount);
        }

        info!("Mounting filesystem...");
        let session = fuser::spawn_mount2(filesystem, &args.mount_point, &mount_options)?;
        notifier_reg.install(session.notifier());
        info!("AgentHarborFS FUSE mounted; blocking until unmount");
        match session.guard.join() {
            Ok(Ok(())) => info!("FUSE session exited cleanly"),
            Ok(Err(err)) => return Err(err.into()),
            Err(panic) => {
                return Err(anyhow!("FUSE session panicked: {:?}", panic));
            }
        }
    }

    #[cfg(not(any(target_os = "linux", all(target_os = "macos", feature = "fuse"))))]
    {
        warn!("FUSE support not available on this platform.");
        info!(
            "AgentHarborFS core initialized successfully with config: {:?}",
            config
        );
        info!("FUSE mounting requires Linux or macOS with FUSE/macFUSE installed.");
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::NamedTempFile;

    /// Verifies that load_config returns a valid default FsConfig when no
    /// configuration file path is provided.
    #[test]
    fn test_config_loading_default() {
        let config = load_config_from_path(None).unwrap();
        assert!(config.enable_xattrs);
        assert!(!config.enable_ads);
    }

    /// Verifies that load_config correctly parses a JSON configuration file
    /// and applies all specified settings to the returned FsConfig.
    #[test]
    fn test_config_loading_from_file() {
        let mut temp_file = NamedTempFile::new().unwrap();
        let config_json = r#"{
            "case_sensitivity": "Sensitive",
            "memory": {
                "max_bytes_in_memory": 1048576,
                "spill_directory": null
            },
            "limits": {
                "max_open_handles": 100,
                "max_branches": 10,
                "max_snapshots": 50
            },
            "cache": {
                "attr_ttl_ms": 500,
                "entry_ttl_ms": 500,
                "negative_ttl_ms": 500,
                "enable_readdir_plus": false,
                "auto_cache": false,
                "writeback_cache": true
            },
            "enable_xattrs": false,
            "enable_ads": true,
            "track_events": true,
            "security": {
                "enforce_posix_permissions": false,
                "default_uid": 0,
                "default_gid": 0,
                "enable_windows_acl_compat": false,
                "root_bypass_permissions": false
            },
            "backstore": {
                "InMemory": null
            },
            "overlay": {
                "enabled": false,
                "lower_root": null,
                "copyup_mode": "Lazy"
            },
            "interpose": {
                "enabled": false,
                "max_copy_bytes": 1048576,
                "require_reflink": false,
                "allow_windows_reparse": false
            }
        }"#;
        temp_file.write_all(config_json.as_bytes()).unwrap();
        temp_file.flush().unwrap();

        let config_path = Some(temp_file.path().to_path_buf());
        let config = load_config_from_path(config_path).unwrap();

        assert_eq!(config.limits.max_open_handles, 100);
        assert_eq!(config.limits.max_branches, 10);
        assert_eq!(config.limits.max_snapshots, 50);
        assert_eq!(config.cache.attr_ttl_ms, 500);
        assert!(!config.enable_xattrs);
        assert!(config.enable_ads);
        assert!(config.track_events);
    }

    /// Verifies that the AgentHarborFsFuse adapter can be successfully created
    /// with a default FsConfig when the FUSE feature is enabled.
    #[cfg(any(target_os = "linux", all(target_os = "macos", feature = "fuse")))]
    #[test]
    fn test_adapter_creation() {
        let config = FsConfig::default();
        let adapter = AgentHarborFsFuse::new(config);
        assert!(adapter.is_ok());
    }
}
