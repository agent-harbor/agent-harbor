// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Windows interpose shim for AgentFS.
//!
//! This module hooks Win32 filesystem APIs using Detours (via `stackable-hooks`)
//! and forwards operations to the AgentFS daemon over named pipes.
//!
//! The shim is compiled as a cdylib (DLL) and injected into child processes
//! via `DetourCreateProcessWithDllsW`.
//!
//! # Initialization
//!
//! The DLL initialization is split into two phases to respect the Windows
//! loader lock constraint (no blocking I/O during DllMain):
//!
//! 1. **DllMain phase** (`#[ctor::ctor]`): Only reads environment variables
//!    and stores configuration. No I/O, no pipe connections.
//! 2. **Lazy init phase** (first hook call): Connects to the daemon pipe,
//!    performs the handshake, and activates hooks.

pub mod connection;
pub mod error_map;
pub mod hooks;

use once_cell::sync::OnceCell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use connection::DaemonConnection;

/// Global daemon connection, lazily initialized on first hook call.
static CONNECTION: OnceCell<Mutex<DaemonConnection>> = OnceCell::new();

/// Whether the DLL detected a valid configuration (env vars present).
static CONFIGURED: AtomicBool = AtomicBool::new(false);

/// Pipe name read from environment during DLL attach.
static PIPE_NAME: OnceCell<String> = OnceCell::new();

/// The working directory root (canonicalized). Hooks only interpose on paths
/// under this directory and convert them to relative paths for the daemon.
static WORKDIR_ROOT: OnceCell<String> = OnceCell::new();

/// Whether initialization has been attempted (to avoid retrying on failure).
static INIT_ATTEMPTED: AtomicBool = AtomicBool::new(false);

/// Initialize the interpose shim configuration.
///
/// Called from `#[ctor::ctor]` during DLL attach. Only reads environment
/// variables — no I/O or blocking calls (loader lock is held).
pub fn init() {
    let pipe_name = match std::env::var("AGENTFS_INTERPOSE_PIPE") {
        Ok(name) => name,
        Err(_) => {
            // No pipe configured — this process was not launched by InterposeMode.
            return;
        }
    };

    // Read the working directory root — hooks only interpose paths under this dir.
    if let Ok(workdir) = std::env::var("AGENTFS_INTERPOSE_WORKDIR") {
        // Canonicalize to resolve short names (8.3) to long names, then
        // normalize to lowercase with forward slashes for consistent matching.
        let canonical = std::fs::canonicalize(&workdir)
            .unwrap_or_else(|_| std::path::PathBuf::from(&workdir));
        let canonical_str = canonical.to_string_lossy().to_string();
        // Strip \\?\ prefix added by canonicalize on Windows
        let stripped = canonical_str.strip_prefix(r"\\?\").unwrap_or(&canonical_str);
        let normalized = stripped.replace('\\', "/").to_lowercase();
        // Ensure it ends with / for prefix matching
        let with_slash = if normalized.ends_with('/') {
            normalized
        } else {
            format!("{}/", normalized)
        };
        let _ = WORKDIR_ROOT.set(with_slash);
    }

    let _ = PIPE_NAME.set(pipe_name);
    CONFIGURED.store(true, Ordering::Release);
}

/// Check if a path is under the interposed working directory.
/// Returns the path relative to the workdir root (using forward slashes), or None.
///
/// IMPORTANT: This function must NOT call any hooked Win32 APIs (CreateFileW, etc.)
/// to avoid infinite recursion. It uses GetLongPathNameW which is not hooked.
pub fn relativize_path(abs_path: &str) -> Option<String> {
    let root = WORKDIR_ROOT.get()?;

    // Resolve short path names (8.3) to long names using GetLongPathNameW.
    // This API doesn't open files so it won't trigger our hooks.
    let long_path = get_long_path_name(abs_path).unwrap_or_else(|| abs_path.to_string());

    let normalized = long_path.replace('\\', "/").to_lowercase();
    // Root already ends with '/'
    if normalized.starts_with(root.as_str()) {
        let rel_start = root.len(); // root ends with '/' so this skips the separator
        let rel = &long_path[rel_start..];
        let rel = rel.trim_start_matches(['/', '\\']);
        if rel.is_empty() {
            Some(".".to_string())
        } else {
            Some(rel.replace('\\', "/"))
        }
    } else {
        None
    }
}

/// Use GetLongPathNameW to resolve 8.3 short path names.
/// Returns None if the path doesn't exist or can't be resolved.
fn get_long_path_name(path: &str) -> Option<String> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetLongPathNameW(
            lpszShortPath: *const u16,
            lpszLongPath: *mut u16,
            cchBuffer: u32,
        ) -> u32;
    }

    let wide: Vec<u16> = OsStr::new(path)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    // First call to get required buffer size
    let needed = unsafe { GetLongPathNameW(wide.as_ptr(), std::ptr::null_mut(), 0) };
    if needed == 0 {
        return None;
    }

    let mut buf = vec![0u16; needed as usize];
    let len = unsafe { GetLongPathNameW(wide.as_ptr(), buf.as_mut_ptr(), needed) };
    if len == 0 || len >= needed {
        return None;
    }

    use std::os::windows::ffi::OsStringExt;
    let os_string = std::ffi::OsString::from_wide(&buf[..len as usize]);
    os_string.into_string().ok()
}

/// Lazily connect to the daemon. Called on first hook invocation.
///
/// Returns `true` if the connection is ready.
#[allow(dead_code)]
pub fn ensure_connected() -> bool {
    if !CONFIGURED.load(Ordering::Acquire) {
        return false;
    }

    // Fast path: already connected
    if CONNECTION.get().is_some() {
        return true;
    }

    // Only attempt once
    if INIT_ATTEMPTED.swap(true, Ordering::AcqRel) {
        return CONNECTION.get().is_some();
    }

    let pipe_name = match PIPE_NAME.get() {
        Some(name) => name,
        None => return false,
    };

    let log_enabled = std::env::var("AGENTFS_INTERPOSE_LOG")
        .map(|v| v == "1")
        .unwrap_or(false);

    if log_enabled {
        eprintln!("[agentfs-interpose-shim] connecting to {}", pipe_name);
    }

    match DaemonConnection::connect(pipe_name) {
        Ok(conn) => {
            if log_enabled {
                eprintln!("[agentfs-interpose-shim] connected to daemon");
            }
            let _ = CONNECTION.set(Mutex::new(conn));
            true
        }
        Err(e) => {
            let fail_fast = std::env::var("AGENTFS_INTERPOSE_FAIL_FAST")
                .map(|v| v == "1")
                .unwrap_or(false);

            if fail_fast {
                eprintln!(
                    "[agentfs-interpose-shim] FATAL: failed to connect to daemon: {}",
                    e
                );
                std::process::exit(1);
            } else {
                eprintln!(
                    "[agentfs-interpose-shim] WARNING: failed to connect to daemon: {}",
                    e
                );
            }
            false
        }
    }
}

/// Get a reference to the global daemon connection.
#[allow(dead_code)]
pub fn connection() -> Option<&'static Mutex<DaemonConnection>> {
    CONNECTION.get()
}

/// DLL entry point — called when the DLL is loaded into a process.
/// Only reads env vars; actual daemon connection is deferred.
#[ctor::ctor]
fn dll_init() {
    init();
}
