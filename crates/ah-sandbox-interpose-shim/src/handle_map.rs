// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! HANDLE → path tracking for reverse translation.
//!
//! When a file is opened through the sandbox, we record which overlay path
//! was used. This enables `GetFinalPathNameByHandleW` to return the original
//! host path instead of the overlay path, and `SetFileInformationByHandle`
//! to properly translate embedded rename paths.

use std::collections::HashMap;
use std::sync::RwLock;

/// Information about a path associated with a HANDLE.
#[derive(Debug, Clone)]
pub struct PathInfo {
    /// The original host path that was requested (before rewriting).
    pub original_path: String,
    /// The overlay path that was actually used (after rewriting).
    pub overlay_path: String,
}

/// Thread-safe map from HANDLE values to their associated path information.
///
/// HANDLEs are stored as `usize` since they are opaque pointer-sized values.
static HANDLE_MAP: RwLock<Option<HashMap<usize, PathInfo>>> = RwLock::new(None);

/// Initialize the handle map. Must be called once during DLL initialization.
pub fn init() {
    if let Ok(mut map) = HANDLE_MAP.write() {
        if map.is_none() {
            *map = Some(HashMap::new());
        }
    }
}

/// Record a HANDLE → path mapping.
pub fn insert(handle: usize, info: PathInfo) {
    if let Ok(mut guard) = HANDLE_MAP.write() {
        if let Some(map) = guard.as_mut() {
            map.insert(handle, info);
        }
    }
}

/// Remove a HANDLE mapping (e.g., on CloseHandle).
pub fn remove(handle: usize) {
    if let Ok(mut guard) = HANDLE_MAP.write() {
        if let Some(map) = guard.as_mut() {
            map.remove(&handle);
        }
    }
}

/// Look up the original (host) path for a HANDLE.
pub fn get_original_path(handle: usize) -> Option<String> {
    if let Ok(guard) = HANDLE_MAP.read() {
        if let Some(map) = guard.as_ref() {
            return map.get(&handle).map(|info| info.original_path.clone());
        }
    }
    None
}

/// Look up the overlay path for a HANDLE.
pub fn get_overlay_path(handle: usize) -> Option<String> {
    if let Ok(guard) = HANDLE_MAP.read() {
        if let Some(map) = guard.as_ref() {
            return map.get(&handle).map(|info| info.overlay_path.clone());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_insert_and_lookup() {
        init();

        let handle = 0x1234usize;
        insert(
            handle,
            PathInfo {
                original_path: r"C:\Users\test\file.txt".to_string(),
                overlay_path: r"S:\C\Users\test\file.txt".to_string(),
            },
        );

        assert_eq!(
            get_original_path(handle),
            Some(r"C:\Users\test\file.txt".to_string())
        );
        assert_eq!(
            get_overlay_path(handle),
            Some(r"S:\C\Users\test\file.txt".to_string())
        );
    }

    #[test]
    fn test_remove() {
        init();

        let handle = 0x5678usize;
        insert(
            handle,
            PathInfo {
                original_path: "test".to_string(),
                overlay_path: "test_overlay".to_string(),
            },
        );

        assert!(get_original_path(handle).is_some());
        remove(handle);
        assert!(get_original_path(handle).is_none());
    }

    #[test]
    fn test_missing_handle() {
        init();
        assert!(get_original_path(0xDEAD).is_none());
    }
}
