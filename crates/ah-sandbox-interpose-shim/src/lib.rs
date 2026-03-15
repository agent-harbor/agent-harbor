// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Windows sandbox interpose DLL.
//!
//! This cdylib is injected into sandboxed processes via `DetourCreateProcessWithDllsW`.
//! It hooks filesystem, network, and process APIs to enforce sandbox isolation:
//!
//! - **Filesystem**: Rewrites paths from host drives to the AgentFS overlay drive
//! - **Network**: Restricts connections to loopback only (configurable)
//! - **Process**: Filters process enumeration to cohort PIDs only
//! - **Kill isolation**: Blocks termination of non-cohort processes
//!
//! Configuration is read from environment variables set by the sandbox launcher.
//! See [`config::SandboxConfig`] for details.

#![deny(clippy::unwrap_used, clippy::expect_used)]
#![allow(non_snake_case)]

pub mod cohort;
pub mod config;
pub mod handle_map;
pub mod path_rewrite;

// Hook modules are only compiled for the cdylib target, not test binaries.
// The stackable_hooks::hook! macro generates extern symbols that are only
// resolvable when linked as a DLL with Detours.
#[cfg(all(windows, not(test)))]
mod hooks_fs;
#[cfg(all(windows, not(test)))]
mod hooks_net;
#[cfg(all(windows, not(test)))]
mod hooks_proc;

use config::NetPolicy;
use once_cell::sync::OnceCell;
use path_rewrite::PathRewriter;

/// Global path rewriter, initialized from env vars during DLL attach.
static REWRITER: OnceCell<PathRewriter> = OnceCell::new();

/// Global network policy, initialized from env vars during DLL attach.
static NET_POLICY: OnceCell<NetPolicy> = OnceCell::new();

fn debug(msg: &str) {
    let enabled = std::env::var("AH_SANDBOX_LOG")
        .map(|v| matches!(v.as_str(), "1" | "true" | "TRUE" | "yes" | "YES"))
        .unwrap_or(false);
    if enabled {
        eprintln!("[ah-sandbox-interpose] {msg}");
    }
}

/// DLL entry point — called when the DLL is loaded into a process.
///
/// Reads configuration from environment variables, initializes the path rewriter,
/// cohort tracker, and enables all hooks.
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
        "initialize: overlay_drive={}, session_id={}, net_policy={:?}",
        config.overlay_drive, config.session_id, config.net_policy
    ));

    // Initialize path rewriter
    let _ = REWRITER.set(PathRewriter::new(&config.overlay_drive));

    // Initialize network policy
    let _ = NET_POLICY.set(config.net_policy);

    // Initialize handle map
    handle_map::init();

    // Initialize cohort PID tracking
    cohort::init(&config.initial_cohort_pids);

    // Enable auto-propagation so child processes also get the DLL injected
    stackable_hooks::enable_auto_propagation();

    // Enable all hooks
    stackable_hooks::enable_hooks();

    debug("initialize: sandbox shim active");
}
