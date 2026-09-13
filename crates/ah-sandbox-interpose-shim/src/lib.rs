// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Windows sandbox interpose DLL.
//!
//! This cdylib is injected into sandboxed processes via `DetourCreateProcessWithDllsW`.
//! It hooks filesystem, network, and process APIs to enforce sandbox isolation:
//!
//! - **Filesystem**: Rewrites paths from host drives to the AgentHarborFS overlay drive
//! - **Network**: Restricts connections to loopback only (configurable)
//! - **Process**: Filters process enumeration to cohort PIDs only
//! - **Kill isolation**: Blocks termination of non-cohort processes
//! - **Dynamic approval**: Optionally consults a supervisor process for unknown paths (M3)
//!
//! Configuration is read from environment variables set by the sandbox launcher.
//! See [`config::SandboxConfig`] for details.

#![deny(clippy::unwrap_used, clippy::expect_used)]
#![allow(non_snake_case)]

pub mod cohort;
pub mod config;
pub mod handle_map;
pub mod path_rewrite;
pub mod supervisor_client;

// Hook modules are only compiled for the cdylib target, not test binaries.
// The stackable_hooks::hook! macro generates extern symbols that are only
// resolvable when linked as a DLL with Detours.
#[cfg(all(windows, not(test)))]
mod hooks_fs;
#[cfg(all(windows, not(test)))]
mod hooks_net;
#[cfg(all(windows, not(test)))]
mod hooks_proc;

/// Port window configuration for session port isolation.
#[derive(Debug, Clone, Copy)]
pub struct PortWindow {
    /// Base port of the window (first allowed port).
    pub base: u16,
    /// Number of ports in the window.
    pub count: u16,
}

// Global state used by hook modules and public query functions.
// The hook modules are only compiled for the cdylib target
// (`cfg(all(windows, not(test)))`), so on non-Windows targets AND in
// Windows test builds these statics have no live reader. We keep them
// defined unconditionally so the crate exposes a stable API surface,
// and gate `dead_code` accordingly.
#[cfg_attr(not(all(windows, not(test))), allow(unused_imports))]
use config::NetPolicy;
use once_cell::sync::OnceCell;
#[cfg_attr(not(all(windows, not(test))), allow(unused_imports))]
use path_rewrite::PathRewriter;
#[cfg_attr(not(all(windows, not(test))), allow(unused_imports))]
use supervisor_client::SupervisorClient;

/// Global path rewriter, initialized from env vars during DLL attach.
#[cfg_attr(not(all(windows, not(test))), allow(dead_code))]
static REWRITER: OnceCell<PathRewriter> = OnceCell::new();

/// Global network policy, initialized from env vars during DLL attach.
#[cfg_attr(not(all(windows, not(test))), allow(dead_code))]
static NET_POLICY: OnceCell<NetPolicy> = OnceCell::new();

/// Global port window configuration for session port isolation (M4).
/// `None` when port windowing is disabled (port_base == 0).
static PORT_WINDOW: OnceCell<Option<PortWindow>> = OnceCell::new();

/// Global supervisor client for dynamic approval (M3).
/// `None` when dynamic approval is disabled (backward compatible with M0/M1/M2).
static SUPERVISOR_CLIENT: OnceCell<Option<SupervisorClient>> = OnceCell::new();

#[cfg_attr(not(all(windows, not(test))), allow(dead_code))]
#[allow(clippy::disallowed_methods)] // DLL shim uses eprintln for debug output
fn debug(msg: &str) {
    let enabled = std::env::var("AH_SANDBOX_LOG")
        .map(|v| matches!(v.as_str(), "1" | "true" | "TRUE" | "yes" | "YES"))
        .unwrap_or(false);
    if enabled {
        eprintln!("[ah-sandbox-interpose] {msg}");
    }
}

/// Check if a port is allowed by the port window policy.
///
/// Returns `true` if the port window is disabled (port_base == 0) OR if the
/// port falls within the configured window `[base, base + count)`.
pub fn check_port_allowed(port: u16) -> bool {
    match PORT_WINDOW.get() {
        Some(Some(pw)) => port >= pw.base && port < pw.base.saturating_add(pw.count),
        // Port window disabled or not yet initialized — allow all
        _ => true,
    }
}

/// Rewrite a port number into the session's port window.
///
/// If the port window is enabled, maps `original_port` to `base + (original_port % count)`.
/// If the port window is disabled, returns the original port unchanged.
pub fn rewrite_port(original_port: u16) -> u16 {
    match PORT_WINDOW.get() {
        Some(Some(pw)) if pw.count > 0 => pw.base.wrapping_add(original_port % pw.count),
        _ => original_port,
    }
}

/// Get the current port window configuration, if enabled.
pub fn get_port_window() -> Option<PortWindow> {
    PORT_WINDOW.get().copied().flatten()
}

/// Standalone port rewriting computation (does not depend on global state).
///
/// Maps `original_port` into the port window: `base + (original_port % count)`.
/// Useful for testing without initializing globals.
pub fn compute_rewrite_port(original_port: u16, base: u16, count: u16) -> u16 {
    if count == 0 {
        return original_port;
    }
    base.wrapping_add(original_port % count)
}

/// Standalone port window check (does not depend on global state).
///
/// Returns true if the port falls within `[base, base + count)`.
pub fn compute_port_allowed(port: u16, base: u16, count: u16) -> bool {
    port >= base && port < base.saturating_add(count)
}

/// Check with the supervisor client whether a path access should be allowed.
///
/// Returns `true` if allowed or if dynamic approval is disabled.
/// Returns `false` if denied.
pub fn check_supervisor_access(
    path: &str,
    operation: ah_sandbox_supervisor_proto::FsOperation,
) -> bool {
    match SUPERVISOR_CLIENT.get() {
        Some(Some(client)) => client.check_access(path, operation),
        // No supervisor configured -- allow all (backward compatible)
        _ => true,
    }
}

/// DLL entry point — called when the DLL is loaded into a process.
///
/// Reads configuration from environment variables, initializes the path rewriter,
/// cohort tracker, supervisor client, and enables all hooks.
#[cfg(all(windows, not(test)))]
#[ctor::ctor]
fn initialize_sandbox_shim() {
    debug("initialize: begin");

    let config = match config::SandboxConfig::from_env() {
        Some(c) => c,
        None => {
            debug("initialize: AH_SANDBOX_OVERLAY_DRIVE not set, sandbox disabled");
            stackable_hooks::disable_hooks();
            return;
        }
    };

    debug(&format!(
        "initialize: overlay_drive={}, session_id={}, net_policy={:?}, dynamic_approval={}",
        config.overlay_drive, config.session_id, config.net_policy, config.dynamic_approval
    ));

    // Initialize path rewriter (only when an overlay drive is configured;
    // an empty overlay_drive means sandbox mode without filesystem isolation,
    // e.g. Job Object + network isolation only).
    if !config.overlay_drive.is_empty() {
        let _ = REWRITER.set(PathRewriter::new(&config.overlay_drive));
    }

    // Initialize network policy
    let _ = NET_POLICY.set(config.net_policy);

    // Initialize port window
    if config.port_base > 0 && config.port_count > 0 {
        debug(&format!(
            "initialize: port window base={}, count={}",
            config.port_base, config.port_count
        ));
        let _ = PORT_WINDOW.set(Some(PortWindow {
            base: config.port_base,
            count: config.port_count,
        }));
    } else {
        debug("initialize: port window disabled");
        let _ = PORT_WINDOW.set(None);
    }

    // Initialize handle map
    handle_map::init();

    // Initialize cohort PID tracking
    cohort::init(&config.initial_cohort_pids);

    // Initialize supervisor client if dynamic approval is enabled
    if config.dynamic_approval {
        debug(&format!(
            "initialize: supervisor IPC enabled, pipe={}",
            config.ipc_pipe
        ));
        let client = SupervisorClient::new(
            &config.ipc_pipe,
            &config.session_id,
            config.approval_timeout_ms,
            config.pre_approved_paths.clone(),
            config.blacklisted_paths.clone(),
        );
        let _ = SUPERVISOR_CLIENT.set(Some(client));
    } else {
        debug("initialize: supervisor IPC disabled (no pipe configured)");
        let _ = SUPERVISOR_CLIENT.set(None);
    }

    // Enable auto-propagation so child processes also get the DLL injected
    stackable_hooks::enable_auto_propagation();

    // Enable all hooks
    stackable_hooks::enable_hooks();

    debug("initialize: sandbox shim active");
}

#[cfg(test)]
mod port_window_tests {
    use super::*;

    // ── compute_rewrite_port tests ───────────────────────────────────

    #[test]
    fn test_rewrite_port_basic() {
        // base=10000, count=100: port 8080 -> 10000 + (8080 % 100) = 10080
        assert_eq!(compute_rewrite_port(8080, 10000, 100), 10080);
    }

    #[test]
    fn test_rewrite_port_wraps_around() {
        // base=10000, count=100: port 8199 -> 10000 + (8199 % 100) = 10099
        assert_eq!(compute_rewrite_port(8199, 10000, 100), 10099);
        // port 8200 -> 10000 + (8200 % 100) = 10000
        assert_eq!(compute_rewrite_port(8200, 10000, 100), 10000);
    }

    #[test]
    fn test_rewrite_port_zero_count_returns_original() {
        assert_eq!(compute_rewrite_port(8080, 10000, 0), 8080);
    }

    #[test]
    fn test_rewrite_port_count_one() {
        // count=1: all ports map to base
        assert_eq!(compute_rewrite_port(0, 10000, 1), 10000);
        assert_eq!(compute_rewrite_port(8080, 10000, 1), 10000);
        assert_eq!(compute_rewrite_port(65535, 10000, 1), 10000);
    }

    #[test]
    fn test_rewrite_port_consistency() {
        // Same port always maps to the same result (deterministic)
        let base = 20000;
        let count = 200;
        let port = 3000;
        let r1 = compute_rewrite_port(port, base, count);
        let r2 = compute_rewrite_port(port, base, count);
        assert_eq!(r1, r2);
    }

    #[test]
    fn test_rewrite_port_different_sessions() {
        // Different base values give different results for the same port
        let port = 8080;
        let r1 = compute_rewrite_port(port, 10000, 100);
        let r2 = compute_rewrite_port(port, 10100, 100);
        assert_ne!(r1, r2);
        assert_eq!(r1, 10080);
        assert_eq!(r2, 10180);
    }

    #[test]
    fn test_rewrite_port_high_base() {
        // High base near u16 max — wrapping_add handles overflow gracefully
        let result = compute_rewrite_port(50, 65400, 100);
        // 65400 + (50 % 100) = 65400 + 50 = 65450
        assert_eq!(result, 65450);
    }

    #[test]
    fn test_rewrite_port_overflow_wraps() {
        // When base + (port % count) would exceed u16 max, wrapping_add wraps
        let result = compute_rewrite_port(50, 65500, 100);
        // 65500 + 50 = 65550 which overflows u16 (max 65535)
        // wrapping_add: 65550 - 65536 = 14
        assert_eq!(result, 65500u16.wrapping_add(50));
    }

    // ── compute_port_allowed tests ───────────────────────────────────

    #[test]
    fn test_port_allowed_within_window() {
        assert!(compute_port_allowed(10000, 10000, 100));
        assert!(compute_port_allowed(10050, 10000, 100));
        assert!(compute_port_allowed(10099, 10000, 100));
    }

    #[test]
    fn test_port_allowed_at_boundary() {
        // base=10000, count=100: window is [10000, 10100)
        assert!(compute_port_allowed(10000, 10000, 100)); // lower bound inclusive
        assert!(!compute_port_allowed(10100, 10000, 100)); // upper bound exclusive
    }

    #[test]
    fn test_port_not_allowed_outside_window() {
        assert!(!compute_port_allowed(9999, 10000, 100));
        assert!(!compute_port_allowed(10100, 10000, 100));
        assert!(!compute_port_allowed(8080, 10000, 100));
        assert!(!compute_port_allowed(0, 10000, 100));
    }

    #[test]
    fn test_port_allowed_zero_count() {
        // count=0: saturating_add(0) = base, so window is [base, base) which is empty
        assert!(!compute_port_allowed(10000, 10000, 0));
    }

    #[test]
    fn test_rewrite_produces_allowed_port() {
        // A rewritten port should always be within the window
        let base: u16 = 10000;
        let count: u16 = 100;
        for original in [0u16, 1, 80, 443, 8080, 8443, 9999, 65535] {
            let rewritten = compute_rewrite_port(original, base, count);
            assert!(
                compute_port_allowed(rewritten, base, count),
                "rewrite of port {} to {} should be within window [{}, {})",
                original,
                rewritten,
                base,
                base + count
            );
        }
    }
}
