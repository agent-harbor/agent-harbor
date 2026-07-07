// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Every test in this file wires up unix-only APIs (std::os::unix,
// PermissionsExt, UnixStream, tokio::net::UnixStream, libc mmap/iovec);
// nothing here runs on Windows in practice, so gate the whole test
// target on unix to keep the Windows workspace build green.
#![cfg(unix)]

//! Integration tests for SIP binary path rewriting on macOS.
//!
//! These tests verify that the SIP rewriting mechanism correctly rewrites
//! paths when auto-propagation is enabled and sandbox-tools binaries are available.

#![cfg(any(target_os = "macos", target_os = "ios"))]

use std::ffi::{CStr, CString};
use std::fs;
use std::os::raw::c_char;
use tempfile::tempdir;

use stackable_hooks::sip_rewrite::{SipRewriteState, rewrite_sip_path};

/// Environment variable name for sandbox tools directory.
const ENV_SANDBOX_TOOLS_DIR: &str = "AH_SANDBOX_TOOLS_DIR";

/// Helper to run a test with a temporary sandbox-tools directory set up.
/// Ensures proper cleanup even if the test panics.
fn with_sandbox_tools<F, R>(binaries: &[&str], f: F) -> R
where
    F: FnOnce(&std::path::Path) -> R,
{
    let tmp = tempdir().expect("create temp dir");
    let bin_dir = tmp.path().join("bin");
    fs::create_dir_all(&bin_dir).expect("create bin dir");

    for binary in binaries {
        let binary_path = bin_dir.join(binary);
        fs::write(&binary_path, "#!/bin/sh\necho mock\n").expect("write binary");
        // Make executable
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&binary_path, fs::Permissions::from_mode(0o755))
                .expect("set permissions");
        }
    }

    // Set environment variable
    let prev_value = std::env::var(ENV_SANDBOX_TOOLS_DIR).ok();
    std::env::set_var(ENV_SANDBOX_TOOLS_DIR, tmp.path().to_str().unwrap());

    let result = f(tmp.path());

    // Restore previous state
    match prev_value {
        Some(v) => std::env::set_var(ENV_SANDBOX_TOOLS_DIR, v),
        None => std::env::remove_var(ENV_SANDBOX_TOOLS_DIR),
    }

    result
}

/// Helper to run a test without sandbox-tools directory set.
fn without_sandbox_tools<F, R>(f: F) -> R
where
    F: FnOnce() -> R,
{
    let prev_value = std::env::var(ENV_SANDBOX_TOOLS_DIR).ok();
    std::env::remove_var(ENV_SANDBOX_TOOLS_DIR);

    let result = f();

    if let Some(v) = prev_value {
        std::env::set_var(ENV_SANDBOX_TOOLS_DIR, v);
    }

    result
}

// =============================================================================
// Basic rewrite_sip_path tests
// =============================================================================

/// Verifies that all four SIP-protected prefixes (/bin/, /usr/bin/, /sbin/,
/// /usr/sbin/) are correctly rewritten when sandbox-tools binaries exist.
#[test]
fn rewrite_all_sip_protected_prefixes() {
    // Test all four SIP-protected prefixes
    let prefixes = ["/bin/", "/usr/bin/", "/sbin/", "/usr/sbin/"];

    with_sandbox_tools(&["testcmd"], |tools_dir| {
        for prefix in prefixes {
            let path = format!("{}testcmd", prefix);
            let result = rewrite_sip_path(path.as_bytes());
            assert!(
                result.is_some(),
                "Path {} should be rewritten when binary exists",
                path
            );

            let expected = tools_dir.join("bin").join("testcmd");
            assert_eq!(
                result.unwrap().to_str().unwrap(),
                expected.to_str().unwrap(),
                "Path {} should be rewritten to sandbox-tools equivalent",
                path
            );
        }
    });
}

/// Verifies that paths outside SIP-protected directories (e.g., /usr/local/bin,
/// /opt/homebrew/bin, relative paths) are not rewritten.
#[test]
fn no_rewrite_for_non_sip_paths() {
    with_sandbox_tools(&["myapp"], |_| {
        // Various non-SIP paths should not be rewritten
        let non_sip_paths = [
            b"/home/user/myapp".as_slice(),
            b"/usr/local/bin/myapp",
            b"/opt/homebrew/bin/myapp",
            b"/Applications/MyApp.app/Contents/MacOS/myapp",
            b"/private/var/tmp/myapp",
            b"./relative/path/myapp",
            b"myapp", // bare command name
        ];

        for path in non_sip_paths {
            let result = rewrite_sip_path(path);
            assert!(
                result.is_none(),
                "Non-SIP path {:?} should not be rewritten",
                String::from_utf8_lossy(path)
            );
        }
    });
}

/// Verifies that nested paths under SIP directories (e.g., /bin/subdir/bash)
/// are not rewritten, only direct binaries.
#[test]
fn no_rewrite_for_nested_sip_paths() {
    with_sandbox_tools(&["bash", "nested"], |_| {
        // Nested paths under SIP directories should not be rewritten
        let nested_paths = [
            b"/bin/subdir/bash".as_slice(),
            b"/usr/bin/a/b/c",
            b"/sbin/nested/command",
            b"/usr/sbin/deep/path/cmd",
        ];

        for path in nested_paths {
            let result = rewrite_sip_path(path);
            assert!(
                result.is_none(),
                "Nested path {:?} should not be rewritten",
                String::from_utf8_lossy(path)
            );
        }
    });
}

/// Verifies that SIP paths are not rewritten when the corresponding binary
/// does not exist in the sandbox-tools directory.
#[test]
fn no_rewrite_when_binary_missing() {
    with_sandbox_tools(&["bash"], |_| {
        // Only bash exists in sandbox-tools
        let missing_binaries = [
            b"/bin/sh".as_slice(),
            b"/usr/bin/python3",
            b"/sbin/mount",
            b"/usr/sbin/chroot",
        ];

        for path in missing_binaries {
            let result = rewrite_sip_path(path);
            assert!(
                result.is_none(),
                "Path {:?} should not be rewritten when binary not in sandbox-tools",
                String::from_utf8_lossy(path)
            );
        }

        // But bash should be rewritten
        let bash_result = rewrite_sip_path(b"/bin/bash");
        assert!(bash_result.is_some(), "/bin/bash should be rewritten");
    });
}

/// Verifies that SIP paths are not rewritten when the AH_SANDBOX_TOOLS_DIR
/// environment variable is not set.
#[test]
fn no_rewrite_without_sandbox_tools_dir() {
    without_sandbox_tools(|| {
        let sip_paths = [
            b"/bin/bash".as_slice(),
            b"/usr/bin/python3",
            b"/sbin/ifconfig",
        ];

        for path in sip_paths {
            let result = rewrite_sip_path(path);
            assert!(
                result.is_none(),
                "Path {:?} should not be rewritten without AH_SANDBOX_TOOLS_DIR",
                String::from_utf8_lossy(path)
            );
        }
    });
}

// =============================================================================
// SipRewriteState tests
// =============================================================================

/// Verifies that SipRewriteState handles null pointer input gracefully.
#[test]
fn sip_rewrite_state_null_path() {
    let state = unsafe { SipRewriteState::from_c_path(std::ptr::null()) };
    assert!(
        state.path_ptr().is_none(),
        "NULL path should not produce a rewritten path"
    );
}

/// Verifies that the CString in SipRewriteState remains valid for the struct's
/// lifetime, ensuring safe pointer access for exec calls.
#[test]
fn sip_rewrite_state_preserves_cstring_lifetime() {
    with_sandbox_tools(&["bash", "cat", "ls"], |tools_dir| {
        for binary in ["bash", "cat", "ls"] {
            let path = CString::new(format!("/bin/{}", binary)).unwrap();
            let state = unsafe { SipRewriteState::from_c_path(path.as_ptr()) };

            let ptr = state.path_ptr();
            assert!(ptr.is_some(), "/bin/{} should be rewritten", binary);

            // The pointer should be valid for the lifetime of state
            let rewritten_str = unsafe { CStr::from_ptr(ptr.unwrap()) };
            let expected = tools_dir.join("bin").join(binary);
            assert_eq!(
                rewritten_str.to_str().unwrap(),
                expected.to_str().unwrap(),
                "Rewritten path for {} should match sandbox-tools path",
                binary
            );
        }
    });
}

/// Verifies that SipRewriteState returns None for non-SIP paths and
/// SIP paths where the binary is missing from sandbox-tools.
#[test]
fn sip_rewrite_state_no_rewrite_preserves_none() {
    with_sandbox_tools(&["bash"], |_| {
        // Non-SIP path
        let path = CString::new("/usr/local/bin/custom").unwrap();
        let state = unsafe { SipRewriteState::from_c_path(path.as_ptr()) };
        assert!(
            state.path_ptr().is_none(),
            "Non-SIP path should return None"
        );

        // SIP path but binary not in sandbox-tools
        let path = CString::new("/bin/missing").unwrap();
        let state = unsafe { SipRewriteState::from_c_path(path.as_ptr()) };
        assert!(
            state.path_ptr().is_none(),
            "Missing binary should return None"
        );
    });
}

// =============================================================================
// Common shell/interpreter rewriting tests
// =============================================================================

/// Verifies that common shells, interpreters, and utilities (bash, python3,
/// cat, grep, etc.) are correctly rewritten from both /bin/ and /usr/bin/.
#[test]
fn common_shells_and_interpreters() {
    // Test common binaries that would typically be in sandbox-tools
    let common_binaries = [
        "bash", "sh", "zsh", "dash", "fish", // shells
        "python3", "python", "perl", "ruby", // interpreters
        "cat", "ls", "grep", "sed", "awk", // coreutils
        "env", "xargs", "find", // common utilities
    ];

    with_sandbox_tools(&common_binaries, |tools_dir| {
        for binary in common_binaries {
            // Test /bin/ prefix
            let path = format!("/bin/{}", binary);
            let result = rewrite_sip_path(path.as_bytes());
            assert!(result.is_some(), "/bin/{} should be rewritten", binary);

            let expected = tools_dir.join("bin").join(binary);
            assert_eq!(
                result.unwrap().to_str().unwrap(),
                expected.to_str().unwrap()
            );

            // Test /usr/bin/ prefix
            let path = format!("/usr/bin/{}", binary);
            let result = rewrite_sip_path(path.as_bytes());
            assert!(result.is_some(), "/usr/bin/{} should be rewritten", binary);

            assert_eq!(
                result.unwrap().to_str().unwrap(),
                expected.to_str().unwrap()
            );
        }
    });
}

// =============================================================================
// Edge case tests
// =============================================================================

/// Verifies that invalid UTF-8 byte sequences are handled gracefully without
/// crashing, returning None instead.
#[test]
fn utf8_handling() {
    with_sandbox_tools(&[], |_| {
        // Invalid UTF-8 should not crash, just return None
        let invalid_utf8 = [0xff, 0xfe, 0x00]; // Invalid UTF-8 with null terminator
        let result = rewrite_sip_path(&invalid_utf8[..2]); // Exclude null terminator
        assert!(result.is_none(), "Invalid UTF-8 should return None");
    });
}

/// Verifies that empty paths are handled gracefully, returning None.
#[test]
fn empty_path() {
    with_sandbox_tools(&["bash"], |_| {
        let result = rewrite_sip_path(b"");
        assert!(result.is_none(), "Empty path should return None");
    });
}

/// Verifies that binary names with special characters (hyphens, underscores,
/// dots) are correctly handled and rewritten.
#[test]
fn path_with_special_characters() {
    // Binaries with special characters in names (unlikely but should handle)
    with_sandbox_tools(&["test-cmd", "test_cmd", "test.cmd"], |tools_dir| {
        for binary in ["test-cmd", "test_cmd", "test.cmd"] {
            let path = format!("/bin/{}", binary);
            let result = rewrite_sip_path(path.as_bytes());
            assert!(result.is_some(), "/bin/{} should be rewritten", binary);

            let expected = tools_dir.join("bin").join(binary);
            assert_eq!(
                result.unwrap().to_str().unwrap(),
                expected.to_str().unwrap()
            );
        }
    });
}

// =============================================================================
// Concurrency safety tests (basic)
// =============================================================================

/// Verifies that concurrent calls to rewrite_sip_path from multiple threads
/// do not cause data races or panics.
#[test]
fn concurrent_access_to_rewrite() {
    use std::sync::Arc;
    use std::thread;

    with_sandbox_tools(&["bash", "cat", "ls", "grep"], |_| {
        let paths: Arc<Vec<&[u8]>> = Arc::new(vec![
            b"/bin/bash",
            b"/usr/bin/cat",
            b"/bin/ls",
            b"/usr/bin/grep",
            b"/home/user/app", // non-SIP
        ]);

        let handles: Vec<_> = (0..4)
            .map(|_| {
                let paths = Arc::clone(&paths);
                thread::spawn(move || {
                    for _ in 0..100 {
                        for path in paths.iter() {
                            let _ = rewrite_sip_path(path);
                        }
                    }
                })
            })
            .collect();

        for handle in handles {
            handle.join().expect("thread should not panic");
        }
    });
}

// =============================================================================
// Documentation examples
// =============================================================================

/// This test documents the expected behavior and can be used as reference
/// for how SIP rewriting works.
#[test]
fn documented_example() {
    with_sandbox_tools(&["bash"], |tools_dir| {
        // When a process tries to exec /bin/bash, and:
        // 1. At least one library has enabled auto-propagation
        // 2. AH_SANDBOX_TOOLS_DIR is set
        // 3. $AH_SANDBOX_TOOLS_DIR/bin/bash exists
        //
        // Then the path is rewritten to the sandbox-tools equivalent.

        let original_path = "/bin/bash";
        let rewritten =
            rewrite_sip_path(original_path.as_bytes()).expect("should rewrite /bin/bash");

        let expected = tools_dir.join("bin").join("bash");
        assert_eq!(rewritten.to_str().unwrap(), expected.to_str().unwrap());

        // The SipRewriteState is used in propagation hooks to manage lifetime:
        let c_path = CString::new(original_path).unwrap();
        let state = unsafe { SipRewriteState::from_c_path(c_path.as_ptr()) };

        // The rewritten path pointer is valid for the lifetime of state
        let ptr: *const c_char = state.path_ptr().expect("should have rewritten path");

        // Use the pointer in exec call...
        let _ = ptr;
        // After state is dropped, the pointer is invalid
    });
}
