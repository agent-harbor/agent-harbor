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

use config::NetPolicy;
use once_cell::sync::OnceCell;
use path_rewrite::PathRewriter;
use supervisor_client::SupervisorClient;

/// Global path rewriter, initialized from env vars during DLL attach.
static REWRITER: OnceCell<PathRewriter> = OnceCell::new();

/// Global network policy, initialized from env vars during DLL attach.
static NET_POLICY: OnceCell<NetPolicy> = OnceCell::new();

/// Global supervisor client for dynamic approval (M3).
/// `None` when dynamic approval is disabled (backward compatible with M0/M1/M2).
static SUPERVISOR_CLIENT: OnceCell<Option<SupervisorClient>> = OnceCell::new();

fn debug(msg: &str) {
    let enabled = std::env::var("AH_SANDBOX_LOG")
        .map(|v| matches!(v.as_str(), "1" | "true" | "TRUE" | "yes" | "YES"))
        .unwrap_or(false);
    if enabled {
        eprintln!("[ah-sandbox-interpose] {msg}");
    }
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

    // Initialize path rewriter
    let _ = REWRITER.set(PathRewriter::new(&config.overlay_drive));

    // Initialize network policy
    let _ = NET_POLICY.set(config.net_policy);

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
