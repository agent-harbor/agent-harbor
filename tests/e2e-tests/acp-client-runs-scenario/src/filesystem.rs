// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Filesystem operation handlers for test ACP client.
//!
//! Implements file read/write operations for the test harness, with support for
//! validation against scenario expectations.

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use tracing::{debug, info};

/// Manager for file system operations in the test environment
pub struct FilesystemManager {
    /// Base directory for file operations
    base_dir: PathBuf,
}

impl FilesystemManager {
    /// Create a new filesystem manager
    pub fn new(base_dir: impl AsRef<Path>) -> Self {
        Self {
            base_dir: base_dir.as_ref().to_path_buf(),
        }
    }

    /// Read a text file
    pub async fn read_text_file(
        &self,
        path: impl AsRef<Path>,
        offset: Option<usize>,
        limit: Option<usize>,
    ) -> Result<String> {
        let full_path = self.resolve_path(path.as_ref())?;
        debug!("Reading file: {}", full_path.display());

        let content = tokio::fs::read_to_string(&full_path)
            .await
            .with_context(|| format!("Failed to read file: {}", full_path.display()))?;

        // Apply offset and limit if specified
        let lines: Vec<&str> = content.lines().collect();
        let start = offset.unwrap_or(0);
        let end = limit.map(|l| (start + l).min(lines.len())).unwrap_or(lines.len());

        let result = lines[start..end].join("\n");
        Ok(result)
    }

    /// Write a text file
    pub async fn write_text_file(&self, path: impl AsRef<Path>, content: &str) -> Result<()> {
        let full_path = self.resolve_path(path.as_ref())?;
        debug!("Writing file: {}", full_path.display());

        // Create parent directories if needed
        if let Some(parent) = full_path.parent() {
            tokio::fs::create_dir_all(parent).await.with_context(|| {
                format!(
                    "Failed to create parent directories for: {}",
                    full_path.display()
                )
            })?;
        }

        tokio::fs::write(&full_path, content)
            .await
            .with_context(|| format!("Failed to write file: {}", full_path.display()))?;

        info!("Wrote {} bytes to {}", content.len(), full_path.display());
        Ok(())
    }

    /// Resolve a path relative to the base directory
    fn resolve_path(&self, path: &Path) -> Result<PathBuf> {
        if path.is_absolute() {
            Ok(path.to_path_buf())
        } else {
            Ok(self.base_dir.join(path))
        }
    }

    /// Get the base directory
    pub fn base_dir(&self) -> &Path {
        &self.base_dir
    }
}
