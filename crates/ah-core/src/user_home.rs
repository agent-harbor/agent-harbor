// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Real user home directory resolution, bypassing `$HOME`.
//!
//! When Agent Harbor runs inside a sandboxed environment (e.g., Claude Code sets
//! `HOME` to its agent sandbox directory), `$HOME` no longer points to the real
//! OS user home where agent CLIs store their OAuth tokens and API keys.
//!
//! This module provides [`resolve_real_user_home()`] which consults the OS
//! passwd database (via `getpwuid_r`) to determine the *real* user home directory,
//! regardless of what `$HOME` is set to.

use std::path::PathBuf;

/// Resolve the real user home directory from the OS passwd database.
///
/// On Unix: uses `getpwuid_r(getuid())` to read `pw_dir` from `/etc/passwd`
/// (or NSS). Falls back to [`dirs::home_dir()`] (i.e., `$HOME`) if the lookup
/// fails.
///
/// On non-Unix platforms: delegates to [`dirs::home_dir()`], where `$HOME` /
/// `USERPROFILE` is the authoritative source.
///
/// # Why not just use `dirs::home_dir()`?
///
/// `dirs::home_dir()` reads `$HOME`, which may be an agent sandbox path
/// (e.g., `/home/user/.agent-harbor/agents/claude`) instead of the real OS
/// user home (`/home/user`). This is critical for credential copying: Codex
/// stores OAuth tokens at `~/.codex/auth.json`, Claude Code at
/// `~/.claude/credentials.json`, etc. — all under the real home.
#[cfg(unix)]
pub fn resolve_real_user_home() -> Option<PathBuf> {
    // Test-only override: when `_AH_TEST_HOME` is set, return that path
    // instead of consulting the passwd database. This allows unit tests to
    // redirect home-based lookups (credential files, preferred binaries)
    // into a temporary directory without needing to mock libc calls.
    //
    // This variable is deliberately prefixed with `_` to signal that it is
    // an internal, unsupported hook — production code must never set it.
    if let Ok(test_home) = std::env::var("_AH_TEST_HOME") {
        if !test_home.is_empty() {
            return Some(PathBuf::from(test_home));
        }
    }

    resolve_real_user_home_unix().or_else(|| {
        tracing::warn!(
            "Failed to resolve real user home from passwd database, \
             falling back to dirs::home_dir() ($HOME)"
        );
        dirs::home_dir()
    })
}

/// Unix implementation: call `getuid()` + `getpwuid_r()` and extract `pw_dir`.
#[cfg(unix)]
fn resolve_real_user_home_unix() -> Option<PathBuf> {
    use std::ffi::CStr;

    // Buffer size for getpwuid_r. 4096 is generous for most systems.
    // See sysconf(_SC_GETPW_R_SIZE_MAX) — typical default is 1024.
    let mut buf = vec![0u8; 4096];
    let mut passwd: libc::passwd = unsafe { std::mem::zeroed() };
    let mut result: *mut libc::passwd = std::ptr::null_mut();

    let uid = unsafe { libc::getuid() };

    // SAFETY: We pass properly sized buffers and check the return value.
    // The passwd struct and buffer are valid for the duration of the call.
    // getpwuid_r is thread-safe (unlike getpwuid).
    let ret = unsafe {
        libc::getpwuid_r(
            uid,
            &mut passwd,
            buf.as_mut_ptr() as *mut libc::c_char,
            buf.len(),
            &mut result,
        )
    };

    if ret != 0 || result.is_null() {
        tracing::debug!(
            uid,
            ret,
            "getpwuid_r failed or returned no entry for current uid"
        );
        return None;
    }

    // SAFETY: We've verified result is not null and getpwuid_r succeeded.
    // pw_dir is valid as long as we don't modify buf.
    let pw_dir = unsafe { (*result).pw_dir };
    if pw_dir.is_null() {
        tracing::debug!(uid, "getpwuid_r returned null pw_dir");
        return None;
    }

    // SAFETY: pw_dir is a valid null-terminated C string from the passwd database.
    let home_cstr = unsafe { CStr::from_ptr(pw_dir) };
    let home_path = PathBuf::from(home_cstr.to_string_lossy().into_owned());

    if home_path.as_os_str().is_empty() {
        tracing::debug!(uid, "getpwuid_r returned empty pw_dir");
        return None;
    }

    tracing::debug!(uid, home = %home_path.display(), "resolved real user home from passwd");
    Some(home_path)
}

/// Non-Unix fallback: `$HOME` / `USERPROFILE` is the authoritative source on
/// Windows and other platforms.
#[cfg(not(unix))]
pub fn resolve_real_user_home() -> Option<PathBuf> {
    // Test-only override (see Unix implementation for rationale).
    if let Ok(test_home) = std::env::var("_AH_TEST_HOME") {
        if !test_home.is_empty() {
            return Some(PathBuf::from(test_home));
        }
    }
    dirs::home_dir()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies resolve_real_user_home() returns a valid, existing directory
    /// even when $HOME is overridden to a nonexistent path.
    ///
    /// This simulates the sandboxed environment where Claude Code sets HOME
    /// to an agent sandbox directory.
    #[test]
    fn resolve_real_user_home_ignores_env_home_override() {
        // Ensure the test-only override is not set so we exercise the
        // real passwd lookup path.
        let original_test_home = std::env::var("_AH_TEST_HOME").ok();
        std::env::remove_var("_AH_TEST_HOME");

        // Save and override $HOME to a bogus path that definitely isn't the
        // real user home directory.
        let original_home = std::env::var("HOME").ok();
        std::env::set_var("HOME", "/tmp/ah-test-fake-sandbox-home");

        let result = resolve_real_user_home();

        // Restore original $HOME and _AH_TEST_HOME
        match original_home {
            Some(val) => std::env::set_var("HOME", val),
            None => std::env::remove_var("HOME"),
        }
        match original_test_home {
            Some(val) => std::env::set_var("_AH_TEST_HOME", val),
            None => {} // was already unset
        }

        let home = result.expect("resolve_real_user_home should return Some even with fake $HOME");

        // The resolved home should NOT be our fake sandbox path
        assert_ne!(
            home,
            PathBuf::from("/tmp/ah-test-fake-sandbox-home"),
            "resolve_real_user_home() must not return the overridden $HOME"
        );

        // It should be a real directory that exists on the system
        assert!(
            home.is_dir(),
            "resolved real user home {:?} should be an existing directory",
            home
        );
    }

    /// Verifies that _AH_TEST_HOME overrides the passwd-based lookup,
    /// enabling unit tests to redirect home-based file lookups.
    #[test]
    fn test_home_override_takes_precedence() {
        let original = std::env::var("_AH_TEST_HOME").ok();

        let tmp = tempfile::TempDir::new().expect("create temp dir");
        std::env::set_var("_AH_TEST_HOME", tmp.path());

        let result = resolve_real_user_home();

        // Restore
        match original {
            Some(val) => std::env::set_var("_AH_TEST_HOME", val),
            None => std::env::remove_var("_AH_TEST_HOME"),
        }

        assert_eq!(
            result,
            Some(tmp.path().to_path_buf()),
            "_AH_TEST_HOME should override passwd-based resolution"
        );
    }

    /// Verifies that resolve_real_user_home() always returns the passwd pw_dir,
    /// which is stable regardless of $HOME overrides.
    #[test]
    fn resolve_real_user_home_returns_consistent_path() {
        // Call twice — the result should be deterministic (same uid, same passwd entry).
        let first = resolve_real_user_home();
        let second = resolve_real_user_home();

        assert!(first.is_some(), "resolve_real_user_home should return Some");
        assert_eq!(
            first, second,
            "resolve_real_user_home() should return a deterministic result"
        );

        let home = first.unwrap();

        // The resolved path should be an absolute path.
        assert!(
            home.is_absolute(),
            "resolved home {:?} should be an absolute path",
            home
        );

        // It should be a real existing directory on this system.
        assert!(
            home.is_dir(),
            "resolved home {:?} should be an existing directory",
            home
        );
    }
}
