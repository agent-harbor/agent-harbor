// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! File change detection using inotify.
//!
//! This module provides functionality to monitor workspace directories for
//! file changes (create, modify, delete) using Linux's inotify API. File
//! changes are a strong indicator of forward progress for processes that
//! perform file-based work.
//!
//! # Architecture
//!
//! The `FileWatcher` struct wraps an inotify instance and maintains a set
//! of watched directories. It provides a non-blocking `poll()` method to
//! check for and count recent file change events.
//!
//! # Event Types Tracked
//!
//! - `IN_CREATE` - File or directory created
//! - `IN_MODIFY` - File modified
//! - `IN_DELETE` - File or directory deleted
//! - `IN_MOVED_FROM` / `IN_MOVED_TO` - File moved (counts as delete + create)
//! - `IN_CLOSE_WRITE` - File closed after writing
//!
//! # Non-Blocking Operation
//!
//! The watcher uses non-blocking I/O to poll for events. This allows the
//! progress sampler to check for file changes without blocking on the
//! inotify file descriptor.
//!
//! # References
//!
//! - inotify(7) man page: <https://man7.org/linux/man-pages/man7/inotify.7.html>
//! - inotify Rust crate: <https://docs.rs/inotify/>

#![deny(clippy::unwrap_used, clippy::expect_used)]

use inotify::{EventMask, Inotify, WatchDescriptor, WatchMask};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Error type for file watching operations.
#[derive(Debug)]
pub enum FileWatchError {
    /// Failed to initialize inotify.
    InitError(std::io::Error),
    /// Failed to add a watch.
    WatchError {
        path: PathBuf,
        error: std::io::Error,
    },
    /// Failed to read events.
    ReadError(std::io::Error),
}

impl std::fmt::Display for FileWatchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FileWatchError::InitError(e) => write!(f, "failed to initialize inotify: {}", e),
            FileWatchError::WatchError { path, error } => {
                write!(f, "failed to watch '{}': {}", path.display(), error)
            }
            FileWatchError::ReadError(e) => write!(f, "failed to read inotify events: {}", e),
        }
    }
}

impl std::error::Error for FileWatchError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            FileWatchError::InitError(e) => Some(e),
            FileWatchError::WatchError { error, .. } => Some(error),
            FileWatchError::ReadError(e) => Some(e),
        }
    }
}

/// Statistics about file change events.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FileChangeStats {
    /// Number of files created.
    pub creates: u64,
    /// Number of files modified.
    pub modifies: u64,
    /// Number of files deleted.
    pub deletes: u64,
    /// Total number of events (creates + modifies + deletes).
    pub total: u64,
}

impl FileChangeStats {
    /// Creates a new zero-valued stats struct.
    pub fn zero() -> Self {
        Self::default()
    }

    /// Adds another stats struct to this one.
    pub fn add(&mut self, other: &FileChangeStats) {
        self.creates = self.creates.saturating_add(other.creates);
        self.modifies = self.modifies.saturating_add(other.modifies);
        self.deletes = self.deletes.saturating_add(other.deletes);
        self.total = self.total.saturating_add(other.total);
    }

    /// Returns true if no events have been recorded.
    pub fn is_zero(&self) -> bool {
        self.total == 0
    }
}

/// File watcher using inotify for detecting file changes.
///
/// The watcher monitors specified directories for file change events and
/// provides a cumulative count of events since creation or the last reset.
pub struct FileWatcher {
    /// The inotify instance.
    inotify: Inotify,
    /// Map from watch descriptors to paths (for debugging/logging).
    watches: HashMap<WatchDescriptor, PathBuf>,
    /// Cumulative event statistics.
    stats: FileChangeStats,
    /// Buffer for reading events.
    buffer: Vec<u8>,
}

impl std::fmt::Debug for FileWatcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FileWatcher")
            .field("watches", &self.watches.len())
            .field("stats", &self.stats)
            .finish()
    }
}

impl FileWatcher {
    /// Creates a new file watcher.
    ///
    /// # Errors
    ///
    /// Returns an error if inotify initialization fails.
    pub fn new() -> Result<Self, FileWatchError> {
        let inotify = Inotify::init().map_err(FileWatchError::InitError)?;

        Ok(Self {
            inotify,
            watches: HashMap::new(),
            stats: FileChangeStats::zero(),
            // Buffer size of 4096 is sufficient for most use cases
            // Each event is at least 16 bytes + name length
            buffer: vec![0u8; 4096],
        })
    }

    /// Adds a directory to watch for file changes.
    ///
    /// The watcher will monitor the directory (not recursively) for file
    /// create, modify, and delete events.
    ///
    /// # Arguments
    ///
    /// * `path` - The directory path to watch
    ///
    /// # Errors
    ///
    /// Returns an error if the watch cannot be added (e.g., path doesn't exist,
    /// permission denied, or too many watches).
    pub fn add_watch<P: AsRef<Path>>(&mut self, path: P) -> Result<(), FileWatchError> {
        let path = path.as_ref();

        // Watch for create, modify, delete, and move events
        let mask = WatchMask::CREATE
            | WatchMask::MODIFY
            | WatchMask::DELETE
            | WatchMask::MOVED_FROM
            | WatchMask::MOVED_TO
            | WatchMask::CLOSE_WRITE;

        let wd =
            self.inotify.watches().add(path, mask).map_err(|e| FileWatchError::WatchError {
                path: path.to_path_buf(),
                error: e,
            })?;

        self.watches.insert(wd, path.to_path_buf());
        Ok(())
    }

    /// Removes a watched directory.
    ///
    /// # Arguments
    ///
    /// * `path` - The directory path to stop watching
    ///
    /// Returns true if the watch was found and removed, false otherwise.
    pub fn remove_watch<P: AsRef<Path>>(&mut self, path: P) -> bool {
        let path = path.as_ref();

        // Find the watch descriptor for this path
        let wd = self.watches.iter().find(|(_, p)| p.as_path() == path).map(|(wd, _)| wd.clone());

        if let Some(wd) = wd {
            // Remove from inotify (ignore errors, the watch may already be gone)
            let _ = self.inotify.watches().remove(wd.clone());
            self.watches.remove(&wd);
            true
        } else {
            false
        }
    }

    /// Polls for file change events (non-blocking).
    ///
    /// This method reads any pending inotify events and updates the internal
    /// statistics. It uses non-blocking I/O and returns immediately if there
    /// are no events.
    ///
    /// # Returns
    ///
    /// The number of events that were processed in this poll.
    ///
    /// # Errors
    ///
    /// Returns an error if reading events fails for reasons other than
    /// "would block" (EAGAIN/EWOULDBLOCK).
    pub fn poll(&mut self) -> Result<u64, FileWatchError> {
        let events =
            self.inotify.read_events(&mut self.buffer).map_err(FileWatchError::ReadError)?;

        let mut event_count: u64 = 0;

        for event in events {
            // Count events by type
            if event.mask.contains(EventMask::CREATE) || event.mask.contains(EventMask::MOVED_TO) {
                self.stats.creates = self.stats.creates.saturating_add(1);
                event_count = event_count.saturating_add(1);
            }
            if event.mask.contains(EventMask::MODIFY) || event.mask.contains(EventMask::CLOSE_WRITE)
            {
                self.stats.modifies = self.stats.modifies.saturating_add(1);
                event_count = event_count.saturating_add(1);
            }
            if event.mask.contains(EventMask::DELETE) || event.mask.contains(EventMask::MOVED_FROM)
            {
                self.stats.deletes = self.stats.deletes.saturating_add(1);
                event_count = event_count.saturating_add(1);
            }
        }

        self.stats.total = self.stats.total.saturating_add(event_count);
        Ok(event_count)
    }

    /// Returns the current file change statistics.
    ///
    /// These are cumulative counts since the watcher was created or reset.
    pub fn stats(&self) -> FileChangeStats {
        self.stats
    }

    /// Returns the total count of file change events.
    pub fn total_events(&self) -> u64 {
        self.stats.total
    }

    /// Resets the event statistics to zero.
    pub fn reset_stats(&mut self) {
        self.stats = FileChangeStats::zero();
    }

    /// Returns the number of directories being watched.
    pub fn watch_count(&self) -> usize {
        self.watches.len()
    }

    /// Returns true if any directories are being watched.
    pub fn has_watches(&self) -> bool {
        !self.watches.is_empty()
    }
}

/// Builder for creating a `FileWatcher` with initial watches.
#[derive(Debug, Default)]
pub struct FileWatcherBuilder {
    paths: Vec<PathBuf>,
}

impl FileWatcherBuilder {
    /// Creates a new builder.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a path to watch.
    pub fn watch<P: AsRef<Path>>(mut self, path: P) -> Self {
        self.paths.push(path.as_ref().to_path_buf());
        self
    }

    /// Adds multiple paths to watch.
    pub fn watch_all<P: AsRef<Path>, I: IntoIterator<Item = P>>(mut self, paths: I) -> Self {
        for path in paths {
            self.paths.push(path.as_ref().to_path_buf());
        }
        self
    }

    /// Builds the `FileWatcher` with the configured watches.
    ///
    /// # Errors
    ///
    /// Returns an error if inotify initialization fails or any watch cannot
    /// be added.
    pub fn build(self) -> Result<FileWatcher, FileWatchError> {
        let mut watcher = FileWatcher::new()?;
        for path in self.paths {
            watcher.add_watch(&path)?;
        }
        Ok(watcher)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn test_file_change_stats_zero() {
        let stats = FileChangeStats::zero();
        assert_eq!(stats.creates, 0);
        assert_eq!(stats.modifies, 0);
        assert_eq!(stats.deletes, 0);
        assert_eq!(stats.total, 0);
        assert!(stats.is_zero());
    }

    #[test]
    fn test_file_change_stats_add() {
        let mut stats1 = FileChangeStats {
            creates: 5,
            modifies: 3,
            deletes: 2,
            total: 10,
        };
        let stats2 = FileChangeStats {
            creates: 2,
            modifies: 4,
            deletes: 1,
            total: 7,
        };

        stats1.add(&stats2);
        assert_eq!(stats1.creates, 7);
        assert_eq!(stats1.modifies, 7);
        assert_eq!(stats1.deletes, 3);
        assert_eq!(stats1.total, 17);
    }

    #[test]
    fn test_file_watcher_creation() {
        let watcher = FileWatcher::new();
        assert!(watcher.is_ok(), "Failed to create watcher: {:?}", watcher);

        if let Ok(watcher) = watcher {
            assert_eq!(watcher.watch_count(), 0);
            assert!(!watcher.has_watches());
        }
    }

    #[test]
    fn test_file_watcher_builder() {
        let temp_dir = tempfile::tempdir();
        assert!(temp_dir.is_ok());

        if let Ok(temp_dir) = temp_dir {
            let watcher = FileWatcherBuilder::new().watch(temp_dir.path()).build();

            assert!(
                watcher.is_ok(),
                "Failed to build watcher: {:?}",
                watcher.err()
            );

            if let Ok(watcher) = watcher {
                assert_eq!(watcher.watch_count(), 1);
                assert!(watcher.has_watches());
            }
        }
    }

    #[test]
    fn test_file_changes() {
        let temp_dir = tempfile::tempdir();
        assert!(temp_dir.is_ok());

        let temp_dir = match temp_dir {
            Ok(d) => d,
            Err(_) => return,
        };

        let watcher = FileWatcher::new();
        assert!(watcher.is_ok());

        let mut watcher = match watcher {
            Ok(w) => w,
            Err(_) => return,
        };

        let result = watcher.add_watch(temp_dir.path());
        assert!(result.is_ok(), "Failed to add watch: {:?}", result.err());

        // Create a file
        let test_file = temp_dir.path().join("test.txt");
        let write_result = fs::write(&test_file, "hello");
        assert!(write_result.is_ok());

        // Give inotify a moment to register the event
        std::thread::sleep(std::time::Duration::from_millis(50));

        // Poll for events
        let poll_result = watcher.poll();
        assert!(poll_result.is_ok(), "Poll failed: {:?}", poll_result.err());

        // We should have at least one event (create and/or close_write)
        let stats = watcher.stats();
        assert!(
            stats.total > 0,
            "Expected at least one event, got {:?}",
            stats
        );
    }

    #[test]
    fn test_file_watcher_reset_stats() {
        let temp_dir = tempfile::tempdir();
        let temp_dir = match temp_dir {
            Ok(d) => d,
            Err(_) => return,
        };

        let mut watcher = match FileWatcher::new() {
            Ok(w) => w,
            Err(_) => return,
        };

        let _ = watcher.add_watch(temp_dir.path());

        // Create a file
        let test_file = temp_dir.path().join("test.txt");
        let _ = fs::write(&test_file, "hello");

        // Give inotify a moment
        std::thread::sleep(std::time::Duration::from_millis(50));
        let _ = watcher.poll();

        // Stats should be non-zero
        assert!(!watcher.stats().is_zero());

        // Reset stats
        watcher.reset_stats();
        assert!(watcher.stats().is_zero());
        assert_eq!(watcher.total_events(), 0);
    }

    #[test]
    fn test_file_watcher_remove_watch() {
        let temp_dir = tempfile::tempdir();
        let temp_dir = match temp_dir {
            Ok(d) => d,
            Err(_) => return,
        };

        let mut watcher = match FileWatcher::new() {
            Ok(w) => w,
            Err(_) => return,
        };

        let _ = watcher.add_watch(temp_dir.path());
        assert_eq!(watcher.watch_count(), 1);

        let removed = watcher.remove_watch(temp_dir.path());
        assert!(removed);
        assert_eq!(watcher.watch_count(), 0);

        // Removing again should return false
        let removed_again = watcher.remove_watch(temp_dir.path());
        assert!(!removed_again);
    }

    #[test]
    fn test_file_watcher_nonexistent_path() {
        let mut watcher = match FileWatcher::new() {
            Ok(w) => w,
            Err(_) => return,
        };

        let result = watcher.add_watch("/nonexistent/path/that/should/not/exist");
        assert!(result.is_err());
    }

    /// `FileWatcher::poll` counts a file deleted from a watched directory, and
    /// one moved out of it ("`IN_MOVED_FROM` / `IN_MOVED_TO` - File moved
    /// (counts as delete + create)"), in `FileChangeStats::deletes` ("Number
    /// of files deleted"). inotify queues each event before the system call
    /// that caused it returns, so both are pending when `poll` reads them.
    #[test]
    fn a_file_deleted_or_moved_out_of_a_watched_directory_counts_as_a_delete() {
        let watched = tempfile::tempdir().expect("create the watched directory");
        let elsewhere = tempfile::tempdir().expect("create an unwatched directory");
        let deleted = watched.path().join("deleted.txt");
        let moved = watched.path().join("moved.txt");
        fs::write(&deleted, "delete me").expect("create the file to delete");
        fs::write(&moved, "move me").expect("create the file to move");

        // Watched only from here, so creating the two files was no event.
        let mut watcher = FileWatcher::new().expect("initialize inotify");
        watcher.add_watch(watched.path()).expect("watch the directory");
        fs::remove_file(&deleted).expect("delete the file");
        fs::rename(&moved, elsewhere.path().join("moved.txt")).expect("move the file out");

        assert_eq!(watcher.poll().expect("read the two pending events"), 2);
        assert_eq!(
            watcher.stats(),
            FileChangeStats {
                creates: 0,
                modifies: 0,
                deletes: 2,
                total: 2
            }
        );
    }
}
