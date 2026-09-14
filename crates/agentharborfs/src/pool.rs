// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Resource pool manager for pre-provisioned block devices and FSKit mounts.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::SystemTime;

/// Type of pre-provisioned resource in the pool.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PoolResourceType {
    /// RAM disk created via `hdiutil attach -nomount ram://...`
    RamDisk,
    /// Sparse file attached as block device via `hdiutil attach -imagekey diskimage-class=CRawDiskImage`
    SparseDevice,
    /// Mounted AgentHarborFS filesystem with empty FsCore instance
    FskitMount,
}

/// State of a pool entry.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PoolEntryState {
    /// Ready to be acquired by a workspace.
    Ready,
    /// Currently in use by a workspace.
    InUse,
    /// Entry is stale (process that created it is gone, device may be detached).
    Stale,
}

/// Metadata for a single pool entry, persisted as a JSON file.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PoolEntry {
    pub id: String,
    pub resource_type: PoolResourceType,
    pub device_path: Option<String>,
    pub mount_point: Option<PathBuf>,
    pub image_path: Option<PathBuf>,
    pub created_at: SystemTime,
    pub state: PoolEntryState,
    /// Size in bytes (for RAM disks: ram size, for sparse devices: max capacity)
    pub size_bytes: u64,
}

/// Manages a pool of pre-provisioned resources for fast workspace creation.
pub struct ResourcePool {
    pool_dir: PathBuf,
    config: agentharborfs_core::config::ResourcePoolConfig,
}

impl ResourcePool {
    /// Create a new pool manager.
    /// `pool_dir` is the directory where pool entry metadata files are stored.
    pub fn new(pool_dir: PathBuf, config: agentharborfs_core::config::ResourcePoolConfig) -> Self {
        Self { pool_dir, config }
    }

    /// Create a pool with default directory and config, ensuring the pool dir exists.
    ///
    /// This is a convenience constructor that uses `default_pool_dir()` and
    /// `ResourcePoolConfig::default()`, and creates the pool directory if needed.
    pub fn try_default() -> std::io::Result<Self> {
        let pool = Self::new(
            Self::default_pool_dir(),
            agentharborfs_core::config::ResourcePoolConfig::default(),
        );
        pool.ensure_pool_dir()?;
        Ok(pool)
    }

    /// Get the default pool directory for the current platform.
    pub fn default_pool_dir() -> PathBuf {
        #[cfg(target_os = "macos")]
        {
            dirs::cache_dir()
                .unwrap_or_else(|| PathBuf::from("/tmp"))
                .join("agent-harbor")
                .join("resource-pool")
        }
        #[cfg(windows)]
        {
            dirs::cache_dir()
                .unwrap_or_else(std::env::temp_dir)
                .join("agent-harbor")
                .join("resource-pool")
        }
        #[cfg(not(any(target_os = "macos", windows)))]
        {
            std::env::var("XDG_RUNTIME_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|_| {
                    PathBuf::from(format!("/run/user/{}", unsafe { libc::getuid() }))
                })
                .join("agent-harbor")
                .join("resource-pool")
        }
    }

    /// Ensure the pool directory exists.
    pub fn ensure_pool_dir(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.pool_dir)
    }

    /// List all pool entries (reads metadata files from pool directory).
    pub fn list_entries(&self) -> std::io::Result<Vec<PoolEntry>> {
        let mut entries = Vec::new();
        if !self.pool_dir.exists() {
            return Ok(entries);
        }
        for dir_entry in std::fs::read_dir(&self.pool_dir)? {
            let dir_entry = dir_entry?;
            let path = dir_entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("json") {
                match std::fs::read_to_string(&path) {
                    Ok(content) => match serde_json::from_str::<PoolEntry>(&content) {
                        Ok(entry) => entries.push(entry),
                        Err(e) => {
                            tracing::warn!(path = %path.display(), error = %e, "Failed to parse pool entry");
                        }
                    },
                    Err(e) => {
                        tracing::warn!(path = %path.display(), error = %e, "Failed to read pool entry");
                    }
                }
            }
        }
        Ok(entries)
    }

    /// Acquire a ready resource from the pool. Returns None if pool is empty.
    /// Marks the entry as InUse.
    pub fn acquire(&self, resource_type: PoolResourceType) -> std::io::Result<Option<PoolEntry>> {
        let entries = self.list_entries()?;
        for entry in entries {
            if entry.resource_type == resource_type && entry.state == PoolEntryState::Ready {
                let mut acquired = entry;
                acquired.state = PoolEntryState::InUse;
                self.save_entry(&acquired)?;
                return Ok(Some(acquired));
            }
        }
        Ok(None)
    }

    /// Release a resource back to the pool (mark as Ready).
    pub fn release(&self, mut entry: PoolEntry) -> std::io::Result<()> {
        entry.state = PoolEntryState::Ready;
        self.save_entry(&entry)
    }

    /// Remove a pool entry (delete its metadata file).
    pub fn remove_entry(&self, id: &str) -> std::io::Result<()> {
        let path = self.pool_dir.join(format!("{}.json", id));
        if path.exists() {
            std::fs::remove_file(path)?;
        }
        Ok(())
    }

    /// Save a pool entry to its metadata file.
    pub fn save_entry(&self, entry: &PoolEntry) -> std::io::Result<()> {
        self.ensure_pool_dir()?;
        let path = self.pool_dir.join(format!("{}.json", entry.id));
        let content = serde_json::to_string_pretty(entry).map_err(std::io::Error::other)?;
        std::fs::write(path, content)
    }

    /// Get the number of ready entries of a given type.
    pub fn ready_count(&self, resource_type: PoolResourceType) -> std::io::Result<usize> {
        let entries = self.list_entries()?;
        Ok(entries
            .iter()
            .filter(|e| e.resource_type == resource_type && e.state == PoolEntryState::Ready)
            .count())
    }

    /// Get the target pool size from config.
    pub fn target_size(&self) -> u32 {
        self.config.pool_size
    }

    /// How many more resources of the given type need to be created to reach the target.
    pub fn deficit(&self, resource_type: PoolResourceType) -> std::io::Result<u32> {
        let ready = self.ready_count(resource_type)? as u32;
        Ok(self.config.pool_size.saturating_sub(ready))
    }

    /// Remove entries in Stale state.
    pub fn cleanup_stale(&self) -> std::io::Result<Vec<PoolEntry>> {
        let entries = self.list_entries()?;
        let mut stale = Vec::new();
        for entry in entries {
            if entry.state == PoolEntryState::Stale {
                self.remove_entry(&entry.id)?;
                stale.push(entry);
            }
        }
        Ok(stale)
    }

    /// Provision a new sparse device resource and add it to the pool.
    ///
    /// This calls hdiutil utilities to create a backing image and attach it
    /// as a block device. The resulting pool entry is saved with state `Ready`.
    ///
    /// # Arguments
    ///
    /// * `size_mb` - Size of the sparse backing image in megabytes.
    #[cfg(target_os = "macos")]
    pub async fn provision_sparse_device(&self, size_mb: u32) -> std::io::Result<PoolEntry> {
        self.ensure_pool_dir()?;

        let id = uuid::Uuid::new_v4().to_string();
        let image_path = self.pool_dir.join(format!("{}.sparseimage", id));

        // Create the backing image
        crate::hdiutil::create_backing_image(&image_path, size_mb)
            .await
            .map_err(std::io::Error::other)?;

        // Attach it as a raw block device
        let device_path = crate::hdiutil::attach_raw_device(&image_path).await.map_err(|e| {
            // Clean up the image file on attach failure
            let _ = std::fs::remove_file(&image_path);
            std::io::Error::other(e)
        })?;

        let entry = PoolEntry {
            id,
            resource_type: PoolResourceType::SparseDevice,
            device_path: Some(device_path),
            mount_point: None,
            image_path: Some(image_path),
            created_at: SystemTime::now(),
            state: PoolEntryState::Ready,
            size_bytes: (size_mb as u64) * 1024 * 1024,
        };

        self.save_entry(&entry)?;
        Ok(entry)
    }

    /// Destroy a pool entry's resources (detach device, remove image file).
    ///
    /// This detaches the block device (if any) and removes the backing image
    /// file (if any). The pool entry metadata file is also removed.
    #[cfg(target_os = "macos")]
    pub async fn destroy_entry(&self, entry: &PoolEntry) -> std::io::Result<()> {
        // Detach the device if present
        if let Some(ref device_path) = entry.device_path {
            crate::hdiutil::detach_device(device_path)
                .await
                .map_err(std::io::Error::other)?;
        }

        // Remove the backing image file if present
        if let Some(ref image_path) = entry.image_path {
            if image_path.exists() {
                std::fs::remove_file(image_path)?;
            }
        }

        // Remove the pool entry metadata
        self.remove_entry(&entry.id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_pool_acquire_release_cycle() {
        let dir = tempfile::tempdir().unwrap();
        let config = agentharborfs_core::config::ResourcePoolConfig::default();
        let pool = ResourcePool::new(dir.path().to_path_buf(), config);

        // Pool starts empty
        assert_eq!(pool.ready_count(PoolResourceType::SparseDevice).unwrap(), 0);
        assert!(pool.acquire(PoolResourceType::SparseDevice).unwrap().is_none());

        // Add an entry
        let entry = PoolEntry {
            id: "test-1".to_string(),
            resource_type: PoolResourceType::SparseDevice,
            device_path: Some("/dev/disk99".to_string()),
            mount_point: None,
            image_path: Some(PathBuf::from("/tmp/test.sparseimage")),
            created_at: SystemTime::now(),
            state: PoolEntryState::Ready,
            size_bytes: 1024 * 1024 * 50,
        };
        pool.save_entry(&entry).unwrap();

        // Can acquire
        assert_eq!(pool.ready_count(PoolResourceType::SparseDevice).unwrap(), 1);
        let acquired = pool.acquire(PoolResourceType::SparseDevice).unwrap().unwrap();
        assert_eq!(acquired.id, "test-1");
        assert_eq!(acquired.state, PoolEntryState::InUse);

        // Pool is now empty (no more ready)
        assert_eq!(pool.ready_count(PoolResourceType::SparseDevice).unwrap(), 0);

        // Release returns it
        pool.release(acquired).unwrap();
        assert_eq!(pool.ready_count(PoolResourceType::SparseDevice).unwrap(), 1);
    }

    #[test]
    fn test_pool_entry_json_roundtrip() {
        let entry = PoolEntry {
            id: "test-rt".to_string(),
            resource_type: PoolResourceType::RamDisk,
            device_path: Some("/dev/disk5".to_string()),
            mount_point: None,
            image_path: None,
            created_at: SystemTime::now(),
            state: PoolEntryState::Ready,
            size_bytes: 256 * 1024 * 1024,
        };
        let json = serde_json::to_string_pretty(&entry).unwrap();
        let parsed: PoolEntry = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.id, entry.id);
        assert_eq!(parsed.resource_type, PoolResourceType::RamDisk);
    }
}
