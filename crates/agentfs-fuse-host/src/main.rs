// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AgentFS FUSE Host — Linux/macOS filesystem adapter
//!
//! This binary implements a FUSE host that mounts AgentFS volumes
//! using libfuse (Linux) or macFUSE (macOS).

/// Cfg predicate for FUSE support on Linux or macOS
#[cfg(all(feature = "fuse", any(target_os = "linux", target_os = "macos")))]
mod adapter;

#[cfg(all(feature = "fuse", any(target_os = "linux", target_os = "macos")))]
use adapter::AgentFsFuse;
use agentfs_core::FsConfig;
use anyhow::Result;
#[cfg(all(feature = "fuse", any(target_os = "linux", target_os = "macos")))]
use anyhow::anyhow;
use clap::Parser;
use std::fs;
use std::path::PathBuf;
use tracing::info;
#[cfg(not(all(feature = "fuse", any(target_os = "linux", target_os = "macos"))))]
use tracing::warn;

#[derive(Parser)]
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
    /// See AgentFS.md §Overlay Materialization Modes for detailed semantics.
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

fn env_bool(name: &str) -> Option<bool> {
    std::env::var(name).ok().map(|value| {
        matches!(
            value.as_str(),
            "1" | "true" | "TRUE" | "yes" | "YES" | "on" | "ON"
        )
    })
}

fn use_default_permissions(config: &FsConfig) -> bool {
    env_bool("AGENTFS_FUSE_DEFAULT_PERMISSIONS").unwrap_or(
        config.security.root_bypass_permissions || !config.security.enforce_posix_permissions,
    )
}

fn main() -> Result<()> {
    tracing_subscriber::fmt::init();

    let args = Args::parse();

    info!("Starting AgentFS FUSE Host");
    info!("Mount point: {}", args.mount_point.display());

    let mut config = load_config(args.config)?;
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

    let enable_passthrough = std::env::var("AGENTFS_FUSE_PASSTHROUGH")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);

    info!("Configuration loaded: {:?}", config);

    #[cfg(all(feature = "fuse", any(target_os = "linux", target_os = "macos")))]
    {
        let filesystem = AgentFsFuse::new(config.clone())
            .map_err(|e| anyhow!("failed to initialize AgentFS filesystem: {e}"))?;
        let notifier_reg = filesystem.notifier_registration();

        let mut mount_options = vec![
            fuser::MountOption::FSName("agentfs".to_string()),
            fuser::MountOption::Subtype("agentfs".to_string()),
        ];
        if enable_passthrough {
            info!("Passthrough enabled; mounting with nosuid");
            mount_options.push(fuser::MountOption::NoSuid);
        } else {
            mount_options.push(fuser::MountOption::Suid);
        }

        let use_default_permissions = use_default_permissions(&config);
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
        info!("AgentFS FUSE host mounted; blocking until unmount");
        match session.guard.join() {
            Ok(Ok(())) => info!("FUSE session exited cleanly"),
            Ok(Err(err)) => return Err(err.into()),
            Err(panic) => {
                return Err(anyhow!("FUSE session panicked: {:?}", panic));
            }
        }
    }

    #[cfg(not(all(feature = "fuse", any(target_os = "linux", target_os = "macos"))))]
    {
        warn!("FUSE support not compiled in. This binary is for testing only.");
        info!(
            "AgentFS core initialized successfully with config: {:?}",
            config
        );
        info!("To enable FUSE support, compile with: cargo build --features fuse");
        // In a real implementation, we might want to keep the process running
        // or provide alternative functionality
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use agentfs_core::config::SecurityPolicy;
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
    #[cfg(all(feature = "fuse", any(target_os = "linux", target_os = "macos")))]
    #[test]
    fn test_adapter_creation() {
        let config = FsConfig::default();
        let adapter = adapter::AgentFsFuse::new(config);
        assert!(adapter.is_ok());
    }

    #[test]
    fn test_use_default_permissions_follows_config_by_default() {
        let config = FsConfig {
            security: SecurityPolicy {
                enforce_posix_permissions: true,
                root_bypass_permissions: true,
                ..Default::default()
            },
            ..FsConfig::default()
        };

        std::env::remove_var("AGENTFS_FUSE_DEFAULT_PERMISSIONS");
        assert!(use_default_permissions(&config));
    }

    #[test]
    fn test_use_default_permissions_env_override_wins() {
        let config = FsConfig {
            security: SecurityPolicy {
                enforce_posix_permissions: true,
                root_bypass_permissions: true,
                ..Default::default()
            },
            ..FsConfig::default()
        };

        std::env::set_var("AGENTFS_FUSE_DEFAULT_PERMISSIONS", "0");
        assert!(!use_default_permissions(&config));

        std::env::set_var("AGENTFS_FUSE_DEFAULT_PERMISSIONS", "true");
        assert!(use_default_permissions(&config));

        std::env::remove_var("AGENTFS_FUSE_DEFAULT_PERMISSIONS");
    }
}
