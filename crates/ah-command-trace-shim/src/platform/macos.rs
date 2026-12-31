// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! macOS implementation using DYLD interposition with stackable-hooks

use crate::core::{
    self, ENV_DISABLE_AUTO_PROPAGATION, ENV_HIDE_PRELOAD, ENV_HIDE_PRELOAD_SKIP_COUNT, ShimState,
};

use ctor::ctor;
use stackable_hooks::enable_auto_propagation;
use std::fs::OpenOptions;
use std::io::Write as _;
use tracing::info;

// Kept for the historical macOS tests that probe the decision rules
// directly. New callers should use `core::compute_init_decisions`.
#[allow(dead_code)]
const DISABLE_AUTO_PROPAGATION_ENV: &str = ENV_DISABLE_AUTO_PROPAGATION;
const HIDE_PRELOAD_ENV: &str = ENV_HIDE_PRELOAD;
const HIDE_PRELOAD_SKIP_COUNT_ENV: &str = ENV_HIDE_PRELOAD_SKIP_COUNT;

fn preload_hide_skip_count() -> usize {
    std::env::var(HIDE_PRELOAD_SKIP_COUNT_ENV)
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(0)
}

fn should_hide_preload_now(hide_requested: bool, skip_count: usize) -> bool {
    hide_requested && skip_count == 0
}

fn hide_preload_env_if_requested() {
    if std::env::var_os(HIDE_PRELOAD_ENV).is_none() {
        return;
    }

    let skip_count = preload_hide_skip_count();
    if skip_count > 0 {
        log_preload_hide_decision(skip_count, "defer");
        std::env::set_var(HIDE_PRELOAD_SKIP_COUNT_ENV, (skip_count - 1).to_string());
        return;
    }

    if should_hide_preload_now(true, skip_count) {
        log_preload_hide_decision(skip_count, "hide");
        #[cfg(not(ah_shim_own_strip_macos))]
        std::env::remove_var("DYLD_INSERT_LIBRARIES");
        #[cfg(ah_shim_own_strip_macos)]
        remove_own_shim_from_dyld_insert_env();
        std::env::remove_var(HIDE_PRELOAD_SKIP_COUNT_ENV);
    }
}

/// Remove ONLY this shim's own entry from `DYLD_INSERT_LIBRARIES` (preserving
/// every other preloaded library). macOS own-library stripping is gated behind
/// `cfg(ah_shim_own_strip_macos)`; default builds keep standard macOS behavior.
#[cfg(ah_shim_own_strip_macos)]
fn remove_own_shim_from_dyld_insert_env() {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    use std::os::unix::fs::MetadataExt;

    let Some(current) = std::env::var_os("DYLD_INSERT_LIBRARIES") else {
        return;
    };
    let Some(own_path) = stackable_hooks::auto_propagation::own_library_path_bytes() else {
        return;
    };
    let own_id = std::fs::metadata(std::ffi::OsStr::from_bytes(own_path))
        .ok()
        .map(|m| (m.dev(), m.ino()));
    let kept: Vec<&[u8]> = current
        .as_bytes()
        .split(|&b| b == b':')
        .filter(|part| !part.is_empty())
        .filter(|part| {
            if *part == own_path {
                return false;
            }
            if let (Some(own), Ok(meta)) =
                (own_id, std::fs::metadata(std::ffi::OsStr::from_bytes(part)))
            {
                return (meta.dev(), meta.ino()) != own;
            }
            true
        })
        .collect();
    if kept.is_empty() {
        std::env::remove_var("DYLD_INSERT_LIBRARIES");
    } else {
        let mut joined = Vec::new();
        for (i, part) in kept.iter().enumerate() {
            if i > 0 {
                joined.push(b':');
            }
            joined.extend_from_slice(part);
        }
        std::env::set_var(
            "DYLD_INSERT_LIBRARIES",
            std::ffi::OsString::from_vec(joined),
        );
    }
}

fn log_preload_hide_decision(skip_count: usize, action: &str) {
    let Some(path) = preload_hide_debug_log_path() else {
        return;
    };
    let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) else {
        return;
    };
    let dyld_present = std::env::var_os("DYLD_INSERT_LIBRARIES").is_some();
    let executable = std::env::current_exe()
        .ok()
        .map(|path| path.display().to_string())
        .unwrap_or_default();
    // One `write(2)` per line: the file is shared by every shimmed process of
    // a launch, and `O_APPEND` keeps a single small write whole, while
    // `writeln!` on a `File` may split a line into several writes that
    // another process's line can land between.
    let line = format!(
        "{{\"event\":\"preload-hide\",\"pid\":{},\"action\":\"{}\",\"skip_count\":{},\"dyld_present\":{},\"executable\":\"{}\"}}\n",
        std::process::id(),
        action,
        skip_count,
        dyld_present,
        executable.replace('"', "\\\"")
    );
    let _ = file.write_all(line.as_bytes());
}

fn preload_hide_debug_log_path() -> Option<String> {
    if let Ok(path) = std::env::var("AH_CMDTRACE_CONNECT_REDIRECT_LOG") {
        if !path.trim().is_empty() {
            return Some(path);
        }
    }

    let enabled = std::env::var("AH_CMDTRACE_CONNECT_REDIRECT_DEBUG")
        .map(|value| value != "0" && !value.eq_ignore_ascii_case("false"))
        .unwrap_or(false);
    if !enabled {
        return None;
    }

    std::env::var("AH_RAW_TLS_MITM_OUT_DIR")
        .ok()
        .filter(|outdir| !outdir.trim().is_empty())
        .map(|outdir| format!("{outdir}/native-connect-redirect.log"))
}

#[cfg_attr(not(test), allow(dead_code))]
fn should_enable_auto_propagation(
    disable_flag_present: bool,
    preload_hide_skip_count: usize,
) -> bool {
    !disable_flag_present || preload_hide_skip_count > 0
}

/// Initialize the shim on library load
#[ctor]
fn initialize_shim() {
    // Two copies of the shim in one process (an agent given one by its
    // launcher and another propagated by an outer session's shim): only the
    // copy whose hooks run initialises, so the process is connected to one
    // recorder, reported once, and its preload variable handled once
    // (specs/Command-Execution-Tracing.md, "Several copies of the shim").
    if !stackable_hooks::this_copy_is_active() {
        return;
    }
    info!("[ah-command-trace-shim] Initializing macOS shim");

    let state = core::initialize_shim_state();

    // Store the state globally
    core::install_shim_state(state.clone());
    // Latch the exec-time veto's configuration now, while this process is
    // the image the loader started: the first exec hook to ask may run in a
    // child forked from a multithreaded process, which must not initialise
    // anything (`crate::fork_window`).
    let _ = crate::exec_veto::config();
    // The connect redirection's configuration, for the same reason.
    crate::net_redirect::latch_config();

    // Decision-making is shared with Linux and Windows. A launcher may scope
    // the shim to a bounded chain with AH_CMDTRACE_DISABLE_AUTO_PROPAGATION
    // and AH_CMDTRACE_HIDE_PRELOAD_ENV: while
    // AH_CMDTRACE_HIDE_PRELOAD_SKIP_COUNT is still positive, propagation
    // stays enabled just long enough to carry the shim through that bounded
    // wrapper chain; the last hop sees skip count zero, hides
    // DYLD_INSERT_LIBRARIES, and does not propagate the shim further. Agent
    // Harbor's own launchers no longer do (the raw TLS request-capture
    // launch once did, to keep the arm64 dylib out of Apple's arm64e tools,
    // which the propagation hooks now handle themselves:
    // specs/Command-Execution-Tracing.md § 7).
    let decisions = core::compute_init_decisions(&state);
    if decisions.auto_propagation {
        enable_auto_propagation();
    }
    // A child may leave the session by carrying the marker only where no exec
    // veto is configured: with one, every child must meet the hooks.
    if crate::exec_veto::config().is_none() {
        stackable_hooks::auto_propagation::honour_leave_marker();
    }

    if decisions.trace_hooks {
        stackable_hooks::enable_hooks();
        // Eagerly connect and self-report this process, matching the Linux
        // behaviour. Without this, short-lived commands like `echo` would exit
        // before the lazy connection fires, and the trace server would never
        // receive a CommandStart for the initial process.
        let _ = crate::posix::initialize_client();
        info!("[ah-command-trace-shim] Shim initialized with hooks (self-reported)");
    } else if decisions.connect_redirect_hooks {
        stackable_hooks::enable_hooks();
        info!("[ah-command-trace-shim] Shim initialized with connect redirection only");
    } else {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_propagation_can_be_disabled_for_connect_only_sessions() {
        assert!(should_enable_auto_propagation(false, 0));
        assert!(should_enable_auto_propagation(true, 1));
        assert!(!should_enable_auto_propagation(true, 0));
    }

    #[test]
    fn preload_hide_is_deferred_while_skip_count_remains() {
        assert!(!should_hide_preload_now(false, 0));
        assert!(should_hide_preload_now(true, 0));
        assert!(!should_hide_preload_now(true, 1));
    }
}
