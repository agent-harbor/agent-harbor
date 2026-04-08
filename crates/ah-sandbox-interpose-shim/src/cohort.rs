// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cohort PID tracking for process isolation.
//!
//! Maintains a set of PIDs that belong to this sandbox session. Only processes
//! in the cohort are visible to each other; process enumeration and termination
//! APIs are filtered to exclude non-cohort PIDs.

use std::collections::HashSet;
use std::sync::RwLock;

/// Thread-safe set of PIDs in this sandbox cohort.
static COHORT_PIDS: RwLock<Option<HashSet<u32>>> = RwLock::new(None);

/// Initialize the cohort with the given PIDs.
pub fn init(initial_pids: &[u32]) {
    if let Ok(mut guard) = COHORT_PIDS.write() {
        let mut set = HashSet::new();
        // Always include our own PID
        set.insert(std::process::id());
        for &pid in initial_pids {
            set.insert(pid);
        }
        *guard = Some(set);
    }
}

/// Add a PID to the cohort (e.g., when a child process is spawned).
pub fn add(pid: u32) {
    if let Ok(mut guard) = COHORT_PIDS.write() {
        if let Some(set) = guard.as_mut() {
            set.insert(pid);
        }
    }
}

/// Remove a PID from the cohort (e.g., when a process exits).
pub fn remove(pid: u32) {
    if let Ok(mut guard) = COHORT_PIDS.write() {
        if let Some(set) = guard.as_mut() {
            set.remove(&pid);
        }
    }
}

/// Check if a PID is in the cohort.
///
/// Returns `false` if the cohort is not initialized (fail-closed). The process
/// hooks in `hooks_proc.rs` check `is_initialized()` first and bypass filtering
/// when the cohort hasn't been set up, so this function is only reached during
/// active sandbox sessions where fail-closed is the correct default.
pub fn contains(pid: u32) -> bool {
    if let Ok(guard) = COHORT_PIDS.read() {
        if let Some(set) = guard.as_ref() {
            return set.contains(&pid);
        }
    }
    // If cohort is not initialized or the lock is poisoned, fail closed.
    false
}

/// Get all PIDs in the cohort.
pub fn list() -> Vec<u32> {
    if let Ok(guard) = COHORT_PIDS.read() {
        if let Some(set) = guard.as_ref() {
            return set.iter().copied().collect();
        }
    }
    Vec::new()
}

/// Check if the cohort has been initialized.
pub fn is_initialized() -> bool {
    if let Ok(guard) = COHORT_PIDS.read() {
        return guard.is_some();
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    // Tests share global state so we use a single test that exercises
    // all cohort operations sequentially.
    #[test]
    fn test_cohort_operations() {
        // Init with some PIDs
        init(&[100, 200, 300]);

        // Self PID is always included
        assert!(contains(std::process::id()));

        // Initial PIDs are present
        assert!(contains(100));
        assert!(contains(200));
        assert!(contains(300));

        // Unknown PIDs are not present
        assert!(!contains(999));

        // Add a new PID
        add(400);
        assert!(contains(400));

        // Remove a PID
        remove(200);
        assert!(!contains(200));

        // List all PIDs
        let pids = list();
        assert!(pids.contains(&100));
        assert!(!pids.contains(&200));
        assert!(pids.contains(&300));
        assert!(pids.contains(&400));
        assert!(pids.contains(&std::process::id()));

        // Is initialized
        assert!(is_initialized());
    }
}
