// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! macOS implementation using DYLD interposition with stackable-hooks

use crate::core::{self, SHIM_STATE, ShimState};

use ctor::ctor;
use stackable_hooks::enable_auto_propagation;
use tracing::info;

fn hide_preload_env_if_requested() {
    if std::env::var_os("AH_CMDTRACE_HIDE_PRELOAD_ENV").is_some() {
        std::env::remove_var("DYLD_INSERT_LIBRARIES");
    }
}

/// Initialize the shim on library load
#[ctor]
fn initialize_shim() {
    info!("[ah-command-trace-shim] Initializing macOS shim");

    let state = core::initialize_shim_state();

    // Store the state globally
    let _ = SHIM_STATE.set(std::sync::Mutex::new(state.clone()));

    // Always enable auto-propagation for SIP path rewriting to work in child processes.
    // This ensures DYLD_INSERT_LIBRARIES propagates and SIP-protected binaries like
    // /bin/cat get rewritten to sandbox-tools equivalents.
    enable_auto_propagation();

    if let ShimState::Ready { .. } = &state {
        // Enable hooks for command tracing when a socket is configured
        stackable_hooks::enable_hooks();
        // Eagerly connect and self-report this process, matching the Linux
        // behaviour. Without this, short-lived commands like `echo` would exit
        // before the lazy connection fires, and the trace server would never
        // receive a CommandStart for the initial process.
        let _ = crate::posix::initialize_client();
        info!("[ah-command-trace-shim] Shim initialized with hooks (self-reported)");
    } else if crate::net_redirect::is_configured() {
        // No recorder socket is required for TCP connect redirection. Keep this
        // path opt-in through AH_CMDTRACE_CONNECT_REDIRECTS so injection without
        // monitoring config remains fail-open.
        stackable_hooks::enable_hooks();
        info!("[ah-command-trace-shim] Shim initialized with connect redirection only");
    } else {
        // No socket configured - skip hooks but auto-propagation is still active
        info!("[ah-command-trace-shim] Shim in propagation-only mode (no socket configured)");
    }

    hide_preload_env_if_requested();
}

/// Check if the shim is enabled and ready
pub fn is_shim_enabled() -> bool {
    matches!(
        crate::core::get_or_initialize_shim_state().and_then(|s| s.lock().ok()),
        Some(ref state) if matches!(**state, ShimState::Ready { .. })
    )
}

/// Send a keepalive message to verify the shim is working
pub fn send_keepalive() -> Result<(), Box<dyn std::error::Error>> {
    // For now, just return success - the client handles keepalive via connection
    Ok(())
}

// Interposition functions for process creation using stackable-hooks
//
// Notes on edge case handling:
// - Short-lived commands: All fork/exec sequences are captured, even if the process exits quickly
// - Zombie processes: The shim does not interfere with normal process lifecycle management
// - Reparenting: PPID is captured at exec time, which may not reflect the final parent if the parent exits
// - setuid binaries: Shim injection is skipped when AT_SECURE is set (secure execution mode)
// - Failed exec: CommandStart is sent before exec, so failed execs are still recorded with the intended executable

// macOS hooks are defined in posix.rs for cross-platform compatibility
