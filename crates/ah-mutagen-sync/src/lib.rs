// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Mutagen-based file synchronization for multi-OS VM fleets.
//!
//! This crate provides a wrapper around Mutagen for synchronizing working
//! copies to remote VMs. It supports generating `mutagen.yml` configurations
//! from fleet definitions and managing the Mutagen project lifecycle.
//!
//! # Overview
//!
//! Mutagen is a file synchronization tool that provides real-time, bi-directional
//! sync between a local workspace and remote hosts over SSH. This crate abstracts
//! Mutagen's CLI into a Rust library for integration with Agent Harbor's fleet
//! management system.
//!
//! # Features
//!
//! - **Configuration generation**: Generate `mutagen.yml` from fleet definitions
//! - **Lifecycle management**: Start, stop, flush, and query sync status
//! - **Multi-OS support**: Per-OS path mapping (Linux, macOS, Windows)
//! - **Conflict detection**: Parse Mutagen output for sync conflicts
//! - **Async API**: All I/O operations are async via Tokio
//!
//! # Architecture
//!
//! ```text
//! ┌─────────────────────────────────────────────────────────────────┐
//! │                     MutagenProject Lifecycle                     │
//! │                                                                  │
//! │  FleetSyncConfig ──▶ mutagen.yml ──▶ MutagenProject              │
//! │        │                                    │                    │
//! │        ▼                                    ▼                    │
//! │   SyncEntry[]                    start() / flush() / status()   │
//! │   MutagenConfig                  terminate() / is_running()     │
//! └─────────────────────────────────────────────────────────────────┘
//! ```
//!
//! # Quick Start
//!
//! ## Create and Start a Sync Project
//!
//! ```ignore
//! use ah_mutagen_sync::{FleetSyncConfig, MutagenProject, SyncEntry};
//! use ah_domain_types::OperatingSystem;
//! use std::time::Duration;
//!
//! # tokio_test::block_on(async {
//! // Define sync targets
//! let config = FleetSyncConfig::new("agent-harbor")
//!     .with_local_path("/home/user/projects/agent-harbor")
//!     .with_entry(SyncEntry::with_default_path(
//!         "linux-vm",
//!         "user@linux-vm",
//!         "agent-harbor",
//!         OperatingSystem::Linux,
//!     ))
//!     .with_entry(SyncEntry::with_default_path(
//!         "windows-vm",
//!         "admin@windows-vm",
//!         "agent-harbor",
//!         OperatingSystem::Windows,
//!     ));
//!
//! // Create project (generates mutagen.yml)
//! let project = MutagenProject::from_fleet_config(&config)?;
//!
//! // Start syncing
//! project.start().await?;
//!
//! // Before building on remote: flush pending changes
//! project.flush(Duration::from_secs(60)).await?;
//!
//! // Check sync status
//! for status in project.status().await? {
//!     println!("{}: {} (conflicts: {})",
//!         status.name,
//!         status.state,
//!         status.conflicts.len()
//!     );
//! }
//!
//! // Stop syncing when done
//! project.terminate().await?;
//! # Ok::<(), ah_mutagen_sync::MutagenSyncError>(())
//! # });
//! ```
//!
//! ## Generate mutagen.yml Only
//!
//! ```ignore
//! use ah_mutagen_sync::{FleetSyncConfig, SyncEntry, generate_yaml_string};
//! use ah_domain_types::OperatingSystem;
//!
//! let config = FleetSyncConfig::new("my-project")
//!     .with_entry(SyncEntry::new(
//!         "vm1",
//!         "user@vm1.example.com",
//!         "~/workspace/my-project",
//!         OperatingSystem::Linux,
//!     ));
//!
//! let yaml = generate_yaml_string(&config)?;
//! println!("{}", yaml);
//! # Ok::<(), ah_mutagen_sync::MutagenSyncError>(())
//! ```
//!
//! # Per-OS Default Paths
//!
//! | OS      | Default Remote Path       |
//! |---------|---------------------------|
//! | Linux   | `~/workspace/<project>`   |
//! | macOS   | `~/workspace/<project>`   |
//! | Windows | `C:\workspace\<project>`  |
//!
//! # Configuration
//!
//! ## Default Ignores
//!
//! The following paths are ignored by default to avoid syncing build artifacts:
//!
//! - `.git/` - Git repository metadata
//! - `target/` - Rust build output
//! - `node_modules/` - Node.js dependencies
//! - `result/` - Nix build output
//! - `.direnv/` - Direnv cache
//! - `__pycache__/` - Python bytecode cache
//! - `dist/`, `build/` - Common build directories
//!
//! ## Sync Modes
//!
//! - `two-way-resolved` (default): Bi-directional sync, conflicts resolved to alpha
//! - `two-way-safe`: Bi-directional sync, conflicts require manual resolution
//! - `one-way-safe`: Alpha to beta only
//! - `one-way-replica`: Alpha to beta, beta is read-only
//!
//! # Error Handling
//!
//! The crate provides detailed error types via [`MutagenSyncError`]:
//!
//! - `MutagenNotFound`: Mutagen binary is not installed
//! - `ProjectStartFailed`: Failed to start syncing
//! - `FlushTimeout`: Flush operation timed out
//! - `ConflictDetected`: Sync has unresolved conflicts
//! - `Disconnected`: Remote endpoint is unreachable
//!
//! # References
//!
//! - Mutagen documentation: <https://mutagen.io/documentation>
//! - Mutagen GitHub: <https://github.com/mutagen-io/mutagen>

#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub mod config;
pub mod error;
pub mod fenced_sync;
pub mod project;
pub mod status;
pub mod yaml;

// Re-export commonly used types at the crate root.
pub use config::{
    ConflictResolution, DEFAULT_FLUSH_TIMEOUT_SECS, DEFAULT_IGNORES, DEFAULT_MUTAGEN_BINARY,
    DEFAULT_SYNC_MODE, FleetSyncConfig, MutagenConfig, ProjectSyncOverrides, SyncEntry,
    default_remote_path,
};
pub use error::{MutagenSyncError, Result};
pub use project::{MutagenProject, MutagenProjectBuilder};
pub use status::{EndpointStatus, SyncState, SyncStatus};
pub use yaml::{
    IgnoreConfig, MutagenYaml, MutagenYamlBuilder, PermissionsConfig, SyncSessionBuilder,
    SyncSessionYaml, WatchConfig, generate_mutagen_yaml, generate_yaml_string, serialize_yaml,
    write_mutagen_yaml,
};

// Re-export fenced sync types for snapshot integration.
pub use fenced_sync::{
    FenceSnapshotRef, FencedSyncConfig, FencedSyncManager, ProviderDetectionResult,
    detect_best_provider, fenced_flush_with_snapshot, select_provider,
};

// Re-export domain types that are part of our public API.
pub use ah_domain_types::OperatingSystem;
