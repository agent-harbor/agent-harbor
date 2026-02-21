// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AgentFS FUSE Binary
//!
//! Standalone FUSE filesystem host for mounting AgentFS workspaces.
//! This binary is distributed in the `agent-harbor-fs` package.
//!
//! # Usage
//!
//! ```bash
//! # Mount an AgentFS workspace
//! agentfs-fuse /path/to/mountpoint
//!
//! # Mount with configuration file
//! agentfs-fuse /path/to/mountpoint --config config.json
//!
//! # Mount with specific options
//! agentfs-fuse /path/to/mountpoint --allow-other --auto-unmount
//!
//! # Show version
//! agentfs-fuse --version
//! ```
//!
//! # Configuration
//!
//! Configuration can be provided via JSON file (--config) or environment variables.
//! See the AgentFS documentation for available configuration options.

use agentfs_core::FsConfig;
#[cfg(any(target_os = "linux", all(target_os = "macos", feature = "fuse")))]
use agentfs_fuse_host::AgentFsFuse;
use anyhow::Result;
#[cfg(any(target_os = "linux", all(target_os = "macos", feature = "fuse")))]
use anyhow::anyhow;
use clap::Parser;
use std::fs;
use std::path::PathBuf;
use tracing::info;
#[cfg(not(any(target_os = "linux", all(target_os = "macos", feature = "fuse"))))]
use tracing::warn;

/// AgentFS FUSE filesystem host
///
/// Mounts AgentFS workspaces as native filesystems using FUSE (Linux)
/// or macFUSE (macOS). This binary is part of the agent-harbor-fs package.
#[derive(Parser)]
#[command(name = "agentfs-fuse")]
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
    /// Controls whether the entire lower layer is materialized at branch creation time:
    /// - lazy: (default) Files remain in lower layer until first write. O(1) branch creation.
    /// - eager: Copy all files to upper layer at branch creation. ZFS-like isolation.
    /// - clone-eager: Use reflink to materialize files. Falls back to eager if unsupported.
    ///
    /// See AgentFS.md for detailed semantics.
    #[arg(long, value_parser = parse_materialization_mode, default_value = "lazy")]
    overlay_materialization: agentfs_core::MaterializationMode,
}

/// Parse materialization mode from CLI string
fn parse_materialization_mode(s: &str) -> Result<agentfs_core::MaterializationMode, String> {
    use agentfs_core::MaterializationMode;
    match s.to_lowercase().as_str() {
        "lazy" => Ok(MaterializationMode::Lazy),
        "eager" => Ok(MaterializationMode::Eager),
        "clone-eager" | "cloneeager" | "clone_eager" => Ok(MaterializationMode::CloneEager),
        _ => Err(format!(
            "Invalid materialization mode '{}'. Expected one of: lazy, eager, clone-eager",
            s
        )),
    }
}

fn load_config(config_path: Option<PathBuf>) -> Result<FsConfig> {
    match config_path {
        Some(path) => {
            let content = fs::read_to_string(&path)?;
            let config: FsConfig = serde_json::from_str(&content)?;
            Ok(config)
        }
        None => {
            // Default configuration
            Ok(FsConfig::default())
        }
    }
}

fn main() -> Result<()> {
    tracing_subscriber::fmt::init();

    let args = Args::parse();

    info!("Starting AgentFS FUSE");
    info!("Mount point: {}", args.mount_point.display());

    let mut config = load_config(args.config)?;

    // Apply writeback cache setting from CLI or environment
    if args.writeback_cache
        || std::env::var("AGENTFS_FUSE_WRITEBACK_CACHE")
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
        let filesystem = AgentFsFuse::new(config.clone())?;
        let notifier_reg = filesystem.notifier_registration();

        let mut mount_options = vec![
            fuser::MountOption::FSName("agentfs".to_string()),
            fuser::MountOption::Subtype("agentfs".to_string()),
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
                "Disabling kernel default_permissions because root_bypass_permissions=false; AgentFS core will enforce permissions"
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
        info!("AgentFS FUSE mounted; blocking until unmount");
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
            "AgentFS core initialized successfully with config: {:?}",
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
        let config = load_config(None).unwrap();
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
        let config = load_config(config_path).unwrap();

        assert_eq!(config.limits.max_open_handles, 100);
        assert_eq!(config.limits.max_branches, 10);
        assert_eq!(config.limits.max_snapshots, 50);
        assert_eq!(config.cache.attr_ttl_ms, 500);
        assert!(!config.enable_xattrs);
        assert!(config.enable_ads);
        assert!(config.track_events);
    }

    /// Verifies that the AgentFsFuse adapter can be successfully created
    /// with a default FsConfig when the FUSE feature is enabled.
    #[cfg(any(target_os = "linux", all(target_os = "macos", feature = "fuse")))]
    #[test]
    fn test_adapter_creation() {
        let config = FsConfig::default();
        let adapter = AgentFsFuse::new(config);
        assert!(adapter.is_ok());
    }
}
