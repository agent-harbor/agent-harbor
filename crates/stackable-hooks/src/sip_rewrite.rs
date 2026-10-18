// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SIP (System Integrity Protection) binary path rewriting for macOS.
//!
//! On macOS, SIP-protected binaries (under `/bin`, `/usr/bin`, etc.) strip
//! `DYLD_INSERT_LIBRARIES` environment variables, preventing shim injection.
//! This module provides path rewriting to use non-SIP equivalents from a
//! sandbox-tools directory when available.
//!
//! The rewriting is triggered when:
//! - At least one library has enabled auto-propagation
//! - The exec target is under a SIP-protected directory
//! - `AH_SANDBOX_TOOLS_DIR` environment variable is set
//! - A corresponding binary exists in the sandbox-tools directory

use std::ffi::{CStr, CString};
use std::os::raw::c_char;
use std::path::Path;

/// Environment variable name for the sandbox tools directory.
const ENV_SANDBOX_TOOLS_DIR_C: &CStr = c"AH_SANDBOX_TOOLS_DIR";

/// [`ENV_SANDBOX_TOOLS_DIR_C`] as a string, for the tests that set it.
#[cfg(test)]
const ENV_SANDBOX_TOOLS_DIR: &str = "AH_SANDBOX_TOOLS_DIR";

/// Prefixes for SIP-protected binary directories on macOS.
const SIP_PROTECTED_PREFIXES: &[&str] = &["/bin/", "/usr/bin/", "/sbin/", "/usr/sbin/"];

/// Try to rewrite a SIP-protected path to use sandbox-tools equivalent.
///
/// Returns `Some(CString)` with the rewritten path if:
/// - The path starts with a SIP-protected prefix (/bin/, /usr/bin/, etc.)
/// - `AH_SANDBOX_TOOLS_DIR` is set in the environment
/// - The sandbox-tools equivalent exists on disk
///
/// Returns `None` if no rewrite is needed or possible.
pub fn rewrite_sip_path(path: &[u8]) -> Option<CString> {
    let path_str = std::str::from_utf8(path).ok()?;

    // Check if path is under a SIP-protected directory
    let binary_name =
        SIP_PROTECTED_PREFIXES.iter().find_map(|prefix| path_str.strip_prefix(prefix))?;

    // Skip if binary name contains path separators (nested path, not a direct binary)
    if binary_name.contains('/') {
        return None;
    }

    // Get sandbox-tools directory. Read with the C library's `getenv` — this
    // runs inside exec hooks, often in a child just forked, where Rust's own
    // environment lock could be held forever by a thread that no longer
    // exists (the C library resets its own lock in a forked child).
    // SAFETY: a NUL-terminated name; the value is copied at once.
    let raw = unsafe { libc::getenv(ENV_SANDBOX_TOOLS_DIR_C.as_ptr()) };
    if raw.is_null() {
        return None;
    }
    // SAFETY: getenv returned a valid C string.
    let tools_dir = unsafe { CStr::from_ptr(raw) }.to_str().ok()?.to_owned();
    let tools_path = Path::new(&tools_dir);

    // Check if sandbox-tools has this binary
    let candidate = tools_path.join("bin").join(binary_name);
    if candidate.exists() {
        CString::new(candidate.to_string_lossy().into_owned()).ok()
    } else {
        None
    }
}

/// State holder for SIP path rewrite that ensures the CString lives long enough.
///
/// This struct is used by the propagation hooks to hold the rewritten path
/// with a lifetime that extends past the exec call.
pub struct SipRewriteState {
    /// The rewritten path, if any.
    pub rewritten_path: Option<CString>,
}

impl SipRewriteState {
    /// Create a new SIP rewrite state by attempting to rewrite the given path.
    ///
    /// # Safety
    ///
    /// Caller must ensure `path` points to a valid null-terminated C string.
    pub unsafe fn from_c_path(path: *const c_char) -> Self {
        if path.is_null() {
            return Self {
                rewritten_path: None,
            };
        }
        let path_bytes = CStr::from_ptr(path).to_bytes();
        Self {
            rewritten_path: rewrite_sip_path(path_bytes),
        }
    }

    /// Get the path to use for exec: rewritten path if available, otherwise return None
    /// to indicate the original path should be used.
    pub fn path_ptr(&self) -> Option<*const c_char> {
        self.rewritten_path.as_ref().map(|c| c.as_ptr())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    /// Verifies that paths not under SIP-protected directories are not rewritten.
    #[test]
    fn rewrite_sip_path_returns_none_for_non_sip_path() {
        // Path not under /bin or /usr/bin should not be rewritten
        let result = rewrite_sip_path(b"/home/user/myapp");
        assert!(result.is_none());
    }

    /// Verifies that SIP paths are not rewritten when AH_SANDBOX_TOOLS_DIR is unset.
    #[test]
    fn rewrite_sip_path_returns_none_without_tools_dir() {
        // Remove the env var to ensure it's not set
        std::env::remove_var(ENV_SANDBOX_TOOLS_DIR);

        let result = rewrite_sip_path(b"/bin/bash");
        assert!(result.is_none());
    }

    /// Verifies that nested paths under SIP directories (e.g., /bin/subdir/cmd)
    /// are not rewritten, only direct binaries.
    #[test]
    fn rewrite_sip_path_returns_none_for_nested_paths() {
        // Nested paths like /bin/subdir/cmd should not be rewritten
        let result = rewrite_sip_path(b"/bin/subdir/bash");
        assert!(result.is_none());
    }

    /// Verifies that SIP paths are not rewritten when the binary does not exist
    /// in the sandbox-tools directory.
    #[test]
    fn rewrite_sip_path_returns_none_if_binary_not_in_tools() {
        let tmp = tempdir().unwrap();
        let bin_dir = tmp.path().join("bin");
        fs::create_dir_all(&bin_dir).unwrap();
        // Don't create the binary, so it doesn't exist

        std::env::set_var(ENV_SANDBOX_TOOLS_DIR, tmp.path().to_str().unwrap());
        let result = rewrite_sip_path(b"/bin/bash");
        std::env::remove_var(ENV_SANDBOX_TOOLS_DIR);

        assert!(result.is_none());
    }

    /// Verifies that /bin/ paths are correctly rewritten to sandbox-tools
    /// equivalents when the binary exists.
    #[test]
    fn rewrite_sip_path_rewrites_when_binary_exists() {
        let tmp = tempdir().unwrap();
        let bin_dir = tmp.path().join("bin");
        fs::create_dir_all(&bin_dir).unwrap();
        let bash_path = bin_dir.join("bash");
        fs::write(&bash_path, "#!/bin/sh\n").unwrap();

        std::env::set_var(ENV_SANDBOX_TOOLS_DIR, tmp.path().to_str().unwrap());
        let result = rewrite_sip_path(b"/bin/bash");
        std::env::remove_var(ENV_SANDBOX_TOOLS_DIR);

        assert!(result.is_some());
        let rewritten = result.unwrap();
        assert_eq!(rewritten.to_str().unwrap(), bash_path.to_str().unwrap());
    }

    /// Verifies that /usr/bin/ paths are correctly rewritten to sandbox-tools
    /// equivalents when the binary exists.
    #[test]
    fn rewrite_sip_path_handles_usr_bin() {
        let tmp = tempdir().unwrap();
        let bin_dir = tmp.path().join("bin");
        fs::create_dir_all(&bin_dir).unwrap();
        let python_path = bin_dir.join("python3");
        fs::write(&python_path, "#!/bin/sh\n").unwrap();

        std::env::set_var(ENV_SANDBOX_TOOLS_DIR, tmp.path().to_str().unwrap());
        let result = rewrite_sip_path(b"/usr/bin/python3");
        std::env::remove_var(ENV_SANDBOX_TOOLS_DIR);

        assert!(result.is_some());
        let rewritten = result.unwrap();
        assert_eq!(rewritten.to_str().unwrap(), python_path.to_str().unwrap());
    }

    /// Verifies that SipRewriteState handles null pointer input gracefully.
    #[test]
    fn sip_rewrite_state_from_null_ptr() {
        let state = unsafe { SipRewriteState::from_c_path(std::ptr::null()) };
        assert!(state.path_ptr().is_none());
    }

    /// Verifies that SipRewriteState returns None for non-SIP paths.
    #[test]
    fn sip_rewrite_state_from_non_sip_path() {
        let path = CString::new("/home/user/app").unwrap();
        let state = unsafe { SipRewriteState::from_c_path(path.as_ptr()) };
        assert!(state.path_ptr().is_none());
    }

    /// Verifies that the rewritten path pointer remains valid for the lifetime
    /// of the SipRewriteState struct.
    #[test]
    fn sip_rewrite_state_preserves_lifetime() {
        let tmp = tempdir().unwrap();
        let bin_dir = tmp.path().join("bin");
        fs::create_dir_all(&bin_dir).unwrap();
        let cat_path = bin_dir.join("cat");
        fs::write(&cat_path, "#!/bin/sh\n").unwrap();

        std::env::set_var(ENV_SANDBOX_TOOLS_DIR, tmp.path().to_str().unwrap());

        let path = CString::new("/bin/cat").unwrap();
        let state = unsafe { SipRewriteState::from_c_path(path.as_ptr()) };

        // The pointer should be valid as long as state is alive
        let ptr = state.path_ptr();
        assert!(ptr.is_some());

        // Verify the string content
        let rewritten_str = unsafe { CStr::from_ptr(ptr.unwrap()) };
        assert_eq!(rewritten_str.to_str().unwrap(), cat_path.to_str().unwrap());

        std::env::remove_var(ENV_SANDBOX_TOOLS_DIR);
    }
}
