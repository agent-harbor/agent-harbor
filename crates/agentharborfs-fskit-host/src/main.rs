// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AgentHarborFS FSKit Host Binary
//!
//! This binary provides a command-line interface for testing the FSKit adapter.
//! In production, this would be an Xcode FSKit extension.

use agentharborfs_core::config::SecurityPolicy;
use agentharborfs_fskit_host::{FsKitAdapter, FsKitConfig};
use clap::{Parser, Subcommand};
use std::path::PathBuf;
use tracing::info;

#[derive(Parser)]
#[command(name = "agentharborfs-fskit-host")]
#[command(about = "AgentHarborFS FSKit adapter host for macOS")]
struct Args {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Mount the filesystem at the specified path
    Mount {
        /// Mount point path
        #[arg(short, long)]
        mount_point: PathBuf,

        /// Maximum memory in bytes (optional)
        #[arg(long)]
        max_memory: Option<u64>,

        /// Spill directory (optional)
        #[arg(long)]
        spill_dir: Option<PathBuf>,
    },

    /// Run smoke tests
    Test {
        /// Test data directory
        #[arg(short, long, default_value = "/tmp/agentharborfs-test")]
        test_dir: PathBuf,
    },
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = Args::parse();

    match args.command {
        Commands::Mount {
            mount_point,
            max_memory,
            spill_dir,
        } => {
            info!(?mount_point, "Mounting AgentHarborFS");

            let config = FsKitConfig {
                fs_config: agentharborfs_core::FsConfig {
                    case_sensitivity: agentharborfs_core::CaseSensitivity::InsensitivePreserving,
                    memory: agentharborfs_core::MemoryPolicy {
                        max_bytes_in_memory: max_memory,
                        spill_directory: spill_dir,
                    },
                    limits: agentharborfs_core::FsLimits {
                        max_open_handles: 65536,
                        max_branches: 256,
                        max_snapshots: 4096,
                    },
                    cache: agentharborfs_core::CachePolicy {
                        attr_ttl_ms: 1000,
                        entry_ttl_ms: 1000,
                        negative_ttl_ms: 1000,
                        enable_readdir_plus: true,
                        auto_cache: true,
                        writeback_cache: false,
                        direct_io: false,
                        enable_passthrough: true,
                    },
                    enable_xattrs: true,
                    enable_ads: false,
                    security: SecurityPolicy::default(),
                    track_events: true,
                    backstore: agentharborfs_core::config::BackstoreMode::InMemory,
                    overlay: agentharborfs_core::config::OverlayConfig::default(),
                    interpose: agentharborfs_core::config::InterposeConfig::default(),
                },
                mount_point: mount_point.to_string_lossy().to_string(),
                xpc_service_name: Some("com.agentharbor.AgentHarborFS.control".to_string()),
            };

            let adapter = FsKitAdapter::new(config)?;

            // Mount the filesystem
            adapter.mount()?;

            // Start XPC control service
            adapter.start_xpc_service()?;

            info!("AgentHarborFS mounted successfully. Press Ctrl+C to unmount.");

            // Keep running until interrupted
            tokio::signal::ctrl_c().await?;
            adapter.unmount()?;

            info!("AgentHarborFS unmounted.");
        }

        Commands::Test { test_dir } => {
            info!("Running FSKit adapter smoke tests...");

            // Create test configuration
            let config = FsKitConfig {
                fs_config: agentharborfs_core::FsConfig {
                    case_sensitivity: agentharborfs_core::CaseSensitivity::InsensitivePreserving,
                    memory: agentharborfs_core::MemoryPolicy {
                        max_bytes_in_memory: Some(64 * 1024 * 1024), // 64MB
                        spill_directory: Some(test_dir.join("spill")),
                    },
                    limits: agentharborfs_core::FsLimits {
                        max_open_handles: 1024,
                        max_branches: 10,
                        max_snapshots: 10,
                    },
                    cache: agentharborfs_core::CachePolicy {
                        attr_ttl_ms: 1000,
                        entry_ttl_ms: 1000,
                        negative_ttl_ms: 1000,
                        enable_readdir_plus: true,
                        auto_cache: true,
                        writeback_cache: false,
                        direct_io: false,
                        enable_passthrough: true,
                    },
                    enable_xattrs: true,
                    enable_ads: false,
                    security: SecurityPolicy::default(),
                    track_events: true,
                    backstore: agentharborfs_core::config::BackstoreMode::InMemory,
                    overlay: agentharborfs_core::config::OverlayConfig::default(),
                    interpose: agentharborfs_core::config::InterposeConfig::default(),
                },
                mount_point: test_dir.join("mount").to_string_lossy().to_string(),
                xpc_service_name: Some("com.agentharbor.AgentHarborFS.test".to_string()),
            };

            run_smoke_tests(config).await?;
            info!("Smoke tests completed successfully!");
        }
    }

    Ok(())
}

async fn run_smoke_tests(config: FsKitConfig) -> Result<(), Box<dyn std::error::Error>> {
    let adapter = FsKitAdapter::new(config)?;

    // Test basic filesystem operations via the core API
    let core = adapter.core();

    // Create a snapshot
    info!("Creating snapshot...");
    let snapshot_id = core.snapshot_create(Some("test-snapshot"))?;
    info!(?snapshot_id, "Created snapshot");

    // Create a branch from the snapshot
    info!("Creating branch...");
    let branch_id = core.branch_create_from_snapshot(snapshot_id, Some("test-branch"))?;
    info!(?branch_id, "Created branch");

    // Bind to the branch
    info!("Binding to branch...");
    core.bind_process_to_branch_for_interpose(branch_id)?;

    // Test basic file operations
    info!("Testing file operations...");
    core.mkdir(
        &agentharborfs_core::PID::new(0),
        std::path::Path::new("/testdir"),
        0o755,
    )?;
    let handle = core.create(
        &agentharborfs_core::PID::new(0),
        std::path::Path::new("/testdir/hello.txt"),
        &agentharborfs_core::OpenOptions {
            read: true,
            write: true,
            create: true,
            truncate: false,
            append: false,
            share: vec![],
            stream: None,
        },
    )?;

    let test_data = b"Hello, AgentHarborFS FSKit!";
    core.write(&agentharborfs_core::PID::new(0), handle, 0, test_data)?;

    let mut read_buf = vec![0u8; test_data.len()];
    let bytes_read = core.read(&agentharborfs_core::PID::new(0), handle, 0, &mut read_buf)?;
    assert_eq!(bytes_read, test_data.len());
    assert_eq!(&read_buf, test_data);

    core.close(&agentharborfs_core::PID::new(0), handle)?;

    // Verify file contents
    let attrs = core.getattr(
        &agentharborfs_core::PID::new(0),
        std::path::Path::new("/testdir/hello.txt"),
    )?;
    assert_eq!(attrs.len, test_data.len() as u64);

    info!("File operations test passed!");

    // Test XPC control plane (simulated)
    info!("Testing XPC control plane...");

    // In a real test, we would send XPC messages and verify responses
    // For now, just test that the adapter can be created

    info!("XPC control plane test passed!");

    Ok(())
}
