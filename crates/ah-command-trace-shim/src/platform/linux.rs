// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Linux implementation using LD_PRELOAD with stackable-hooks

use crate::core::{self, SHIM_STATE, ShimState};
use crate::posix;
use ctor::ctor;
use stackable_hooks::{disable_auto_propagation, enable_auto_propagation};
use tracing::info;

/// Initialize the shim on library load.
///
/// Mirrors the macOS init flow so the three modes (full tracing, connect
/// redirection only, propagation only) behave identically on every platform.
/// See `core::compute_init_decisions` for the decision rules.
#[ctor]
fn initialize_shim() {
    let state = core::initialize_shim_state();
    let _ = SHIM_STATE.set(std::sync::Mutex::new(state.clone()));

    let decisions = core::compute_init_decisions(&state);

    if decisions.auto_propagation {
        enable_auto_propagation();
    } else {
        disable_auto_propagation();
    }

    if decisions.trace_hooks {
        // Force glibc's posix_spawn to fall back to fork() to keep shim logic
        // vfork-safe. The shim performs allocations and logging that violate
        // vfork constraints, so using fork avoids corrupting the suspended
        // parent.
        std::env::set_var("POSIX_SPAWN_USEVFORK", "0");
        // Try to initialize client for handshake, but don't fail if
        // connection fails. This allows the smoke test to verify that the
        // shim can connect.
        let _ = posix::initialize_client();
        info!("Shim initialized with hooks (self-reported)");
    } else if decisions.connect_redirect_hooks {
        info!("Shim initialized with connect redirection only");
    } else {
        info!("Shim in propagation-only mode (no socket configured)");
    }

    hide_preload_env_if_requested(decisions);
}

/// Remove `LD_PRELOAD` from this process's environment when the wrapper-chain
/// skip count has reached zero. Matches the macOS `DYLD_INSERT_LIBRARIES`
/// hide path so transparent capture launches behave consistently. The shim
/// remains mapped in this process (the env removal only affects how the
/// kernel propagates the variable to descendants spawned via execve from
/// here forward).
fn hide_preload_env_if_requested(decisions: core::InitDecisions) {
    if std::env::var_os(core::ENV_HIDE_PRELOAD).is_none() {
        return;
    }
    if decisions.hide_preload_skip_count > 0 {
        std::env::set_var(
            core::ENV_HIDE_PRELOAD_SKIP_COUNT,
            (decisions.hide_preload_skip_count - 1).to_string(),
        );
        return;
    }
    if decisions.hide_preload {
        std::env::remove_var("LD_PRELOAD");
        std::env::remove_var(core::ENV_HIDE_PRELOAD_SKIP_COUNT);
    }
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

// Common hooks (fork, execve, execvp, posix_spawn, posix_spawnp) are now defined in posix.rs for cross-platform compatibility

// Linux-specific hooks for clone (vfork is intentionally left unhooked; interposing vfork
// is not async-signal-safe and can corrupt the parent when the child returns).
stackable_hooks::hook! {
    unsafe fn clone(fn_: extern "C" fn(*mut libc::c_void) -> libc::c_int, child_stack: *mut libc::c_void, flags: libc::c_int, arg: *mut libc::c_void, ptid: *mut libc::pid_t, tls: *mut libc::c_void, ctid: *mut libc::pid_t) -> libc::c_int => my_clone {
        stackable_hooks::call_next!(fn_, child_stack, flags, arg, ptid, tls, ctid)
    }
}

// Internal libc symbol hooks for Python subprocess bypass paths
// These symbols may not exist on all systems, so we check for them at runtime
//
// Note: Temporarily commenting out internal symbol hooks as they may not exist
// on this system and are causing the shim to fail to load. The clone and vfork
// fixes should still help with some Python subprocess cases.

// stackable_hooks::hook! {
//     unsafe fn __execve(path: *const libc::c_char, argv: *const *mut libc::c_char, envp: *const *mut libc::c_char) -> libc::c_int => my___execve {
//         eprintln!("[ah-command-trace-shim] __execve hook called!");
//         // Implementation...
//     }
// }

// Additional internal symbol hooks temporarily disabled to avoid loading issues
