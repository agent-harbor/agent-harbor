// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Artifact storage for evidence bundles.
//!
//! This module provides persistent storage for hang evidence bundles,
//! allowing them to be saved to disk and retrieved later for analysis
//! or auditing purposes.
//!
//! # Storage Format
//!
//! Evidence bundles are stored as JSON files in a directory structure:
//!
//! ```text
//! base_path/
//!   .gitignore            (`*`, see `ArtifactStore::keep_out_of_git`)
//!   YYYY-MM-DD/
//!     {diagnosis_id}.json
//! ```
//!
//! The date-based directory structure makes it easy to manage retention
//! and identify bundles by time period.
//!
//! # Retention
//!
//! The artifact store supports automatic cleanup of old bundles based on
//! a configurable retention period. Call `cleanup_old()` periodically
//! to remove bundles older than the retention period.
//!
//! # Concurrency
//!
//! The storage operations use atomic file writes to ensure thread safety.
//! Multiple processes can safely store bundles to the same directory.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use super::bundle::HangEvidenceBundle;

/// Default retention period in days for stored artifacts.
const DEFAULT_RETENTION_DAYS: u32 = 30;

/// The ignore file [`ArtifactStore::keep_out_of_git`] writes at the store's root.
const GIT_IGNORE_FILE: &str = ".gitignore";

/// Its contents: everything in the store, the file itself included.
const GIT_IGNORE_CONTENTS: &str = "# Written by Agent Harbor: anti-halting evidence bundles are session\n\
     # diagnostics and are never committed (specs/Agent-Anti-Halting.md).\n\
     *\n";

/// Storage backend for evidence bundles.
///
/// The artifact store manages the persistence of evidence bundles to disk,
/// organizing them by date for easy management and retrieval.
///
/// # Thread Safety
///
/// All storage operations are atomic at the file level, making it safe
/// to use from multiple threads or processes.
///
/// # Example
///
/// ```ignore
/// use std::path::PathBuf;
/// use ah_hang_diag::evidence::{ArtifactStore, HangEvidenceBundle};
/// use ah_hang_diag::Classification;
///
/// let store = ArtifactStore::new(PathBuf::from("/var/lib/ah/artifacts"));
///
/// // Store a bundle
/// let bundle = HangEvidenceBundle::new(1234, Classification::unknown());
/// let path = store.store_bundle(&bundle)?;
///
/// // Retrieve it later
/// let loaded = store.load_bundle(&bundle.diagnosis_id)?;
/// ```
#[derive(Debug, Clone)]
pub struct ArtifactStore {
    /// Base directory for storing artifacts.
    base_path: PathBuf,

    /// Number of days to retain artifacts.
    retention_days: u32,
}

impl ArtifactStore {
    /// Creates a new artifact store with the given base path.
    ///
    /// The default retention period of 30 days is used.
    ///
    /// # Arguments
    ///
    /// * `base_path` - Directory where artifacts will be stored.
    ///
    /// # Note
    ///
    /// The base directory is created if it doesn't exist when
    /// `store_bundle` is called.
    pub fn new(base_path: PathBuf) -> Self {
        Self {
            base_path,
            retention_days: DEFAULT_RETENTION_DAYS,
        }
    }

    /// Creates a new artifact store with a custom retention period.
    ///
    /// # Arguments
    ///
    /// * `base_path` - Directory where artifacts will be stored.
    /// * `days` - Number of days to retain artifacts.
    pub fn with_retention(base_path: PathBuf, days: u32) -> Self {
        Self {
            base_path,
            retention_days: days,
        }
    }

    /// Returns the base path of the artifact store.
    pub fn base_path(&self) -> &Path {
        &self.base_path
    }

    /// Returns the retention period in days.
    pub fn retention_days(&self) -> u32 {
        self.retention_days
    }

    /// Keeps the store's directory out of Git: creates it if needed and
    /// writes a `.gitignore` containing `*` at its root, which ignores the
    /// bundles and itself. Returns whether the file was written.
    ///
    /// A store placed in a working tree (the monitor's default,
    /// `.ah/diagnostics`) must never show in `git status` or be committed
    /// (`specs/Agent-Anti-Halting.md` § "The conclusion, and what reaches the
    /// agent's queue"). A self-ignoring `.gitignore` is chosen over an entry
    /// in the repository's `info/exclude` because it needs no `git` process
    /// and no write outside the store: it applies to whichever repository the
    /// directory is in (a linked worktree, a `GIT_DIR` layout or a nested
    /// repository alike, where `info/exclude` lives in a Git directory that
    /// may be shared with other worktrees or lie outside a sandbox), still
    /// applies when the directory is copied or the repository is initialised
    /// later, ignores nothing beyond the store (the rest of `.ah/` holds
    /// tracked configuration), and is a harmless extra file in a store
    /// outside any working tree.
    ///
    /// Nothing is written when the directory already has a `.gitignore`
    /// (ours from an earlier bundle, or the user's own) or is itself the root
    /// of a working tree (holds `.git`), where `*` would ignore the whole
    /// repository.
    ///
    /// # Errors
    ///
    /// Returns an error if the directory cannot be created or the file
    /// cannot be written; the bundle itself can still be stored.
    pub fn keep_out_of_git(&self) -> Result<bool, io::Error> {
        fs::create_dir_all(&self.base_path)?;
        if fs::symlink_metadata(self.base_path.join(".git")).is_ok() {
            return Ok(false);
        }
        let path = self.base_path.join(GIT_IGNORE_FILE);
        let file = fs::OpenOptions::new().write(true).create_new(true).open(&path);
        match file {
            Ok(mut file) => {
                if let Err(e) = io::Write::write_all(&mut file, GIT_IGNORE_CONTENTS.as_bytes()) {
                    // A truncated file would be taken for ours on every later
                    // call and never completed; remove it so the next bundle
                    // tries again.
                    drop(file);
                    let _ = fs::remove_file(&path);
                    return Err(e);
                }
                Ok(true)
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Stores an evidence bundle and returns the path where it was saved.
    ///
    /// The bundle is stored in a date-based subdirectory with the filename
    /// `{diagnosis_id}.json`.
    ///
    /// # Arguments
    ///
    /// * `bundle` - The evidence bundle to store.
    ///
    /// # Returns
    ///
    /// The full path to the stored file, or an error if storage failed.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - The directory cannot be created
    /// - The file cannot be written
    /// - JSON serialization fails
    pub fn store_bundle(&self, bundle: &HangEvidenceBundle) -> Result<PathBuf, io::Error> {
        // Create date-based subdirectory
        let date_str = bundle.timestamp.format("%Y-%m-%d").to_string();
        let date_dir = self.base_path.join(&date_str);

        // Create directory if it doesn't exist
        fs::create_dir_all(&date_dir)?;

        // Build the file path
        let filename = format!("{}.json", bundle.diagnosis_id);
        let file_path = date_dir.join(&filename);

        // Serialize the bundle to JSON
        let json = serde_json::to_string_pretty(bundle).map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Failed to serialize bundle: {}", e),
            )
        })?;

        // Write atomically by writing to a temp file first, then renaming
        // This ensures concurrent readers don't see partial writes
        let temp_filename = format!(".{}.json.tmp", bundle.diagnosis_id);
        let temp_path = date_dir.join(&temp_filename);

        fs::write(&temp_path, json)?;
        fs::rename(&temp_path, &file_path)?;

        Ok(file_path)
    }

    /// Loads an evidence bundle by its diagnosis ID.
    ///
    /// This method searches the artifact store for a bundle with the
    /// specified diagnosis ID. Since bundles are organized by date,
    /// this requires scanning date directories.
    ///
    /// # Arguments
    ///
    /// * `diagnosis_id` - The unique identifier of the diagnosis.
    ///
    /// # Returns
    ///
    /// The loaded evidence bundle, or an error if not found or invalid.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - The bundle file is not found
    /// - The file cannot be read
    /// - JSON deserialization fails
    pub fn load_bundle(&self, diagnosis_id: &str) -> Result<HangEvidenceBundle, io::Error> {
        // Validate the diagnosis ID to prevent path traversal attacks
        if diagnosis_id.contains('/') || diagnosis_id.contains('\\') || diagnosis_id.contains("..")
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Invalid diagnosis ID: contains path separators",
            ));
        }

        let filename = format!("{}.json", diagnosis_id);

        // Search all date directories for the file
        // This is O(n) where n is the number of date directories, but
        // typically there won't be many (30 days = 30 directories)
        let entries = match fs::read_dir(&self.base_path) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("Bundle not found: {}", diagnosis_id),
                ));
            }
            Err(e) => return Err(e),
        };

        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                let file_path = path.join(&filename);
                if file_path.exists() {
                    return self.load_bundle_from_path(&file_path);
                }
            }
        }

        Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("Bundle not found: {}", diagnosis_id),
        ))
    }

    /// Loads an evidence bundle from a specific file path.
    ///
    /// # Arguments
    ///
    /// * `path` - The path to the bundle file.
    ///
    /// # Returns
    ///
    /// The loaded evidence bundle.
    pub fn load_bundle_from_path(&self, path: &Path) -> Result<HangEvidenceBundle, io::Error> {
        let content = fs::read_to_string(path)?;
        serde_json::from_str(&content).map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Failed to parse bundle: {}", e),
            )
        })
    }

    /// Lists all stored bundle IDs.
    ///
    /// Returns the diagnosis IDs of all bundles in the store.
    /// The list is not sorted in any particular order.
    pub fn list_bundle_ids(&self) -> Result<Vec<String>, io::Error> {
        let mut ids = Vec::new();

        let entries = match fs::read_dir(&self.base_path) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(ids),
            Err(e) => return Err(e),
        };

        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if let Ok(files) = fs::read_dir(&path) {
                    for file in files.flatten() {
                        let file_path = file.path();
                        if let Some(name) = file_path.file_stem() {
                            if let Some(name_str) = name.to_str() {
                                // Skip temp files
                                if !name_str.starts_with('.') {
                                    ids.push(name_str.to_string());
                                }
                            }
                        }
                    }
                }
            }
        }

        Ok(ids)
    }

    /// Cleans up old artifacts that have exceeded the retention period.
    ///
    /// This method removes all artifacts older than `retention_days`.
    /// Empty date directories are also removed.
    ///
    /// # Returns
    ///
    /// The number of artifacts (files) that were removed.
    ///
    /// # Errors
    ///
    /// Returns an error if filesystem operations fail. Partial cleanup
    /// may occur if an error is encountered.
    pub fn cleanup_old(&self) -> Result<usize, io::Error> {
        let cutoff = chrono::Utc::now() - chrono::Duration::days(i64::from(self.retention_days));
        let cutoff_date = cutoff.format("%Y-%m-%d").to_string();

        let mut removed_count = 0;

        let entries = match fs::read_dir(&self.base_path) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
            Err(e) => return Err(e),
        };

        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                // Get directory name (date)
                if let Some(dir_name) = path.file_name().and_then(|n| n.to_str()) {
                    // Compare lexicographically (YYYY-MM-DD format allows this)
                    if dir_name < cutoff_date.as_str() {
                        // Count files before removing
                        if let Ok(files) = fs::read_dir(&path) {
                            removed_count += files.flatten().count();
                        }

                        // Remove the entire directory
                        fs::remove_dir_all(&path)?;
                    }
                }
            }
        }

        Ok(removed_count)
    }

    /// Gets the storage path for a specific date.
    ///
    /// This is useful for testing or for directly accessing bundles
    /// from a known date.
    ///
    /// # Arguments
    ///
    /// * `date` - The date in "YYYY-MM-DD" format.
    ///
    /// # Returns
    ///
    /// The path to the date directory (may not exist).
    pub fn date_path(&self, date: &str) -> PathBuf {
        self.base_path.join(date)
    }

    /// Deletes a specific bundle by its diagnosis ID.
    ///
    /// # Arguments
    ///
    /// * `diagnosis_id` - The unique identifier of the bundle to delete.
    ///
    /// # Returns
    ///
    /// `Ok(())` if the bundle was deleted, or an error if not found.
    pub fn delete_bundle(&self, diagnosis_id: &str) -> Result<(), io::Error> {
        // Validate the diagnosis ID
        if diagnosis_id.contains('/') || diagnosis_id.contains('\\') || diagnosis_id.contains("..")
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Invalid diagnosis ID: contains path separators",
            ));
        }

        let filename = format!("{}.json", diagnosis_id);

        // Search for the file
        let entries = match fs::read_dir(&self.base_path) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("Bundle not found: {}", diagnosis_id),
                ));
            }
            Err(e) => return Err(e),
        };

        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                let file_path = path.join(&filename);
                if file_path.exists() {
                    return fs::remove_file(&file_path);
                }
            }
        }

        Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("Bundle not found: {}", diagnosis_id),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::BlockedCategory;
    use crate::classification::Classification;
    use tempfile::TempDir;

    fn create_test_bundle() -> HangEvidenceBundle {
        let classification = Classification::new(BlockedCategory::Interactive, 0.95);
        HangEvidenceBundle::new(1234, classification)
            .with_command("test-command")
            .with_diagnostic_level(super::super::bundle::DiagnosticLevel::L1)
    }

    #[test]
    fn test_artifact_store_creation() {
        let temp_dir = TempDir::new().map_err(|e| format!("Failed to create temp dir: {}", e));
        let temp_dir = match temp_dir {
            Ok(d) => d,
            Err(e) => panic!("{}", e),
        };

        let store = ArtifactStore::new(temp_dir.path().to_path_buf());
        assert_eq!(store.retention_days(), DEFAULT_RETENTION_DAYS);
        assert_eq!(store.base_path(), temp_dir.path());

        let custom_store = ArtifactStore::with_retention(temp_dir.path().to_path_buf(), 7);
        assert_eq!(custom_store.retention_days(), 7);
    }

    #[test]
    fn test_artifact_storage() {
        let temp_dir = TempDir::new().map_err(|e| format!("Failed to create temp dir: {}", e));
        let temp_dir = match temp_dir {
            Ok(d) => d,
            Err(e) => panic!("{}", e),
        };

        let store = ArtifactStore::new(temp_dir.path().to_path_buf());
        let bundle = create_test_bundle();
        let diagnosis_id = bundle.diagnosis_id.clone();

        // Store the bundle
        let path = store.store_bundle(&bundle);
        assert!(path.is_ok(), "Failed to store bundle: {:?}", path.err());

        let path = match path {
            Ok(p) => p,
            Err(e) => panic!("Failed to store bundle: {}", e),
        };
        assert!(path.exists(), "Stored file doesn't exist");
        assert!(path.to_string_lossy().contains(&diagnosis_id));

        // Load it back
        let loaded = store.load_bundle(&diagnosis_id);
        assert!(loaded.is_ok(), "Failed to load bundle: {:?}", loaded.err());

        let loaded = match loaded {
            Ok(b) => b,
            Err(e) => panic!("Failed to load bundle: {}", e),
        };
        assert_eq!(loaded.diagnosis_id, bundle.diagnosis_id);
        assert_eq!(loaded.pid, bundle.pid);
        assert_eq!(loaded.command, bundle.command);
    }

    #[test]
    fn test_artifact_not_found() {
        let temp_dir = TempDir::new().map_err(|e| format!("Failed to create temp dir: {}", e));
        let temp_dir = match temp_dir {
            Ok(d) => d,
            Err(e) => panic!("{}", e),
        };

        let store = ArtifactStore::new(temp_dir.path().to_path_buf());

        let result = store.load_bundle("nonexistent-id");
        assert!(result.is_err());
        let err = match result {
            Err(e) => e,
            Ok(_) => panic!("Expected error"),
        };
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn test_artifact_path_traversal_prevention() {
        let temp_dir = TempDir::new().map_err(|e| format!("Failed to create temp dir: {}", e));
        let temp_dir = match temp_dir {
            Ok(d) => d,
            Err(e) => panic!("{}", e),
        };

        let store = ArtifactStore::new(temp_dir.path().to_path_buf());

        // Try various path traversal attacks
        let malicious_ids = [
            "../etc/passwd",
            "..\\windows\\system32",
            "foo/../bar",
            "foo/bar",
        ];

        for id in &malicious_ids {
            let result = store.load_bundle(id);
            assert!(result.is_err(), "Should reject malicious ID: {}", id);
            let err = match result {
                Err(e) => e,
                Ok(_) => panic!("Expected error for ID: {}", id),
            };
            assert_eq!(
                err.kind(),
                io::ErrorKind::InvalidInput,
                "Wrong error kind for: {}",
                id
            );
        }
    }

    #[test]
    fn test_artifact_list_bundle_ids() {
        let temp_dir = TempDir::new().map_err(|e| format!("Failed to create temp dir: {}", e));
        let temp_dir = match temp_dir {
            Ok(d) => d,
            Err(e) => panic!("{}", e),
        };

        let store = ArtifactStore::new(temp_dir.path().to_path_buf());

        // Initially empty
        let ids = store.list_bundle_ids();
        assert!(ids.is_ok());
        let ids = match ids {
            Ok(i) => i,
            Err(e) => panic!("Failed to list IDs: {}", e),
        };
        assert!(ids.is_empty());

        // Store some bundles
        let bundle1 = create_test_bundle();
        let bundle2 = create_test_bundle();
        let id1 = bundle1.diagnosis_id.clone();
        let id2 = bundle2.diagnosis_id.clone();

        let _ = store.store_bundle(&bundle1);
        let _ = store.store_bundle(&bundle2);

        // List again
        let ids = store.list_bundle_ids();
        assert!(ids.is_ok());
        let ids = match ids {
            Ok(i) => i,
            Err(e) => panic!("Failed to list IDs: {}", e),
        };
        assert_eq!(ids.len(), 2);
        assert!(ids.contains(&id1));
        assert!(ids.contains(&id2));
    }

    #[test]
    fn test_artifact_delete_bundle() {
        let temp_dir = TempDir::new().map_err(|e| format!("Failed to create temp dir: {}", e));
        let temp_dir = match temp_dir {
            Ok(d) => d,
            Err(e) => panic!("{}", e),
        };

        let store = ArtifactStore::new(temp_dir.path().to_path_buf());
        let bundle = create_test_bundle();
        let diagnosis_id = bundle.diagnosis_id.clone();

        // Store and verify
        let _ = store.store_bundle(&bundle);
        let loaded = store.load_bundle(&diagnosis_id);
        assert!(loaded.is_ok());

        // Delete
        let result = store.delete_bundle(&diagnosis_id);
        assert!(result.is_ok(), "Failed to delete: {:?}", result.err());

        // Verify it's gone
        let loaded = store.load_bundle(&diagnosis_id);
        assert!(loaded.is_err());
    }

    #[test]
    fn test_artifact_cleanup_old() {
        let temp_dir = TempDir::new().map_err(|e| format!("Failed to create temp dir: {}", e));
        let temp_dir = match temp_dir {
            Ok(d) => d,
            Err(e) => panic!("{}", e),
        };

        let store = ArtifactStore::with_retention(temp_dir.path().to_path_buf(), 7);

        // Create an old directory (simulate old artifacts)
        let old_date = "2020-01-01";
        let old_dir = temp_dir.path().join(old_date);
        if let Err(e) = fs::create_dir_all(&old_dir) {
            panic!("Failed to create old directory: {}", e);
        }

        // Create a file in the old directory
        let old_file = old_dir.join("old-bundle.json");
        if let Err(e) = fs::write(&old_file, "{}") {
            panic!("Failed to write old file: {}", e);
        }

        // Store a current bundle
        let bundle = create_test_bundle();
        let current_id = bundle.diagnosis_id.clone();
        let _ = store.store_bundle(&bundle);

        // Run cleanup
        let removed = store.cleanup_old();
        assert!(removed.is_ok(), "Cleanup failed: {:?}", removed.err());
        let removed = match removed {
            Ok(n) => n,
            Err(e) => panic!("Cleanup failed: {}", e),
        };
        assert_eq!(removed, 1, "Should have removed 1 old file");

        // Old directory should be gone
        assert!(!old_dir.exists(), "Old directory should be removed");

        // Current bundle should still exist
        let loaded = store.load_bundle(&current_id);
        assert!(loaded.is_ok(), "Current bundle should still exist");
    }

    #[test]
    fn test_artifact_date_path() {
        let temp_dir = TempDir::new().map_err(|e| format!("Failed to create temp dir: {}", e));
        let temp_dir = match temp_dir {
            Ok(d) => d,
            Err(e) => panic!("{}", e),
        };

        let store = ArtifactStore::new(temp_dir.path().to_path_buf());

        let date_path = store.date_path("2024-01-15");
        assert_eq!(date_path, temp_dir.path().join("2024-01-15"));
    }

    #[test]
    fn test_artifact_concurrent_storage() {
        use std::sync::Arc;
        use std::thread;

        let temp_dir = TempDir::new().map_err(|e| format!("Failed to create temp dir: {}", e));
        let temp_dir = match temp_dir {
            Ok(d) => d,
            Err(e) => panic!("{}", e),
        };

        let store = Arc::new(ArtifactStore::new(temp_dir.path().to_path_buf()));

        // Spawn multiple threads storing bundles concurrently
        let handles: Vec<_> = (0..10)
            .map(|_| {
                let store = Arc::clone(&store);
                thread::spawn(move || {
                    let bundle = create_test_bundle();
                    store.store_bundle(&bundle)
                })
            })
            .collect();

        // Wait for all threads and verify success
        for handle in handles {
            let result = handle.join();
            assert!(result.is_ok(), "Thread panicked");
            let result = match result {
                Ok(r) => r,
                Err(_) => panic!("Thread panicked"),
            };
            assert!(result.is_ok(), "Storage failed: {:?}", result.err());
        }

        // Verify all bundles were stored
        let ids = store.list_bundle_ids();
        assert!(ids.is_ok());
        let ids = match ids {
            Ok(i) => i,
            Err(e) => panic!("Failed to list IDs: {}", e),
        };
        assert_eq!(ids.len(), 10, "Should have stored 10 bundles");
    }

    /// The store ignores itself once, leaves an existing `.gitignore` alone,
    /// and never ignores a directory that is itself a working tree's root.
    #[test]
    fn test_artifact_store_keeps_itself_out_of_git() {
        let temp_dir = TempDir::new().expect("temp dir");
        let base = temp_dir.path().join(".ah/diagnostics");
        let store = ArtifactStore::new(base.clone());
        assert!(store.keep_out_of_git().expect("write the ignore file"));
        let written = fs::read_to_string(base.join(GIT_IGNORE_FILE)).expect("read it");
        assert!(written.lines().any(|line| line == "*"), "{written}");
        assert!(
            !temp_dir.path().join(".ah").join(GIT_IGNORE_FILE).exists(),
            "nothing outside the store is ignored"
        );
        assert!(
            !store.keep_out_of_git().expect("idempotent"),
            "written once"
        );

        let own = temp_dir.path().join("own");
        fs::create_dir_all(&own).expect("create");
        fs::write(own.join(GIT_IGNORE_FILE), "keep.me\n").expect("write");
        assert!(!ArtifactStore::new(own.clone()).keep_out_of_git().expect("keep"));
        assert_eq!(
            fs::read_to_string(own.join(GIT_IGNORE_FILE)).expect("read"),
            "keep.me\n"
        );

        let root = temp_dir.path().join("checkout");
        fs::create_dir_all(root.join(".git")).expect("create");
        assert!(!ArtifactStore::new(root.clone()).keep_out_of_git().expect("skip"));
        assert!(
            !root.join(GIT_IGNORE_FILE).exists(),
            "a repository root is never ignored"
        );

        // The ignore file is not a bundle.
        store.store_bundle(&create_test_bundle()).expect("store");
        assert_eq!(store.list_bundle_ids().expect("list").len(), 1);
    }

    /// A store whose directory was never created holds no bundles: loading
    /// one reports the same "Bundle not found" error, naming the ID, as a
    /// store that exists but lacks the bundle, not the bare error of reading
    /// a missing directory.
    #[test]
    fn test_artifact_load_from_a_store_that_was_never_created() {
        let temp_dir = TempDir::new().expect("temp dir");
        let store = ArtifactStore::new(temp_dir.path().join("never-created"));

        let err = match store.load_bundle("some-id") {
            Err(e) => e,
            Ok(_) => panic!("a store with no directory has no bundles"),
        };
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        assert_eq!(err.to_string(), "Bundle not found: some-id");
    }

    /// A store directory that does not exist yet is simply empty, but one
    /// that cannot be read is an error: listing must not pass off an
    /// unreadable store as a store with no bundles.
    #[test]
    fn test_artifact_list_tells_a_missing_store_from_an_unreadable_one() {
        let temp_dir = TempDir::new().expect("temp dir");

        let missing = ArtifactStore::new(temp_dir.path().join("never-created"));
        assert!(missing.list_bundle_ids().expect("a missing store is empty").is_empty());

        let a_file = temp_dir.path().join("a-file");
        fs::write(&a_file, "not a store").expect("write");
        let unreadable = ArtifactStore::new(a_file);
        assert!(
            unreadable.list_bundle_ids().is_err(),
            "a store path that is a file cannot be listed"
        );
    }

    /// Deleting validates the ID the way loading does: an ID holding a path
    /// separator or a parent-directory component is refused as invalid
    /// input before the store is searched. Each kind of separator counts on
    /// its own: a backslash is a separator on Windows even in an ID with no
    /// slash and no `..`.
    #[test]
    fn test_artifact_delete_rejects_ids_that_loading_rejects() {
        let temp_dir = TempDir::new().expect("temp dir");
        let store = ArtifactStore::new(temp_dir.path().to_path_buf());

        for id in [
            "../etc/passwd",
            "..\\windows\\system32",
            "foo/../bar",
            "foo/bar",
            "foo\\bar",
        ] {
            let err = match store.delete_bundle(id) {
                Err(e) => e,
                Ok(()) => panic!("deleted a bundle with the ID {id:?}"),
            };
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "for the ID {id:?}");
        }
    }
}
