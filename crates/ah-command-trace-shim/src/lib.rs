#![cfg_attr(not(any(target_os = "macos", target_os = "linux")), allow(dead_code))]
// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/// Command Trace Interposition Shim
///
/// This crate provides a cross-platform interposition shim that captures command
/// execution and output streams. It uses:
/// - macOS: DYLD_INSERT_LIBRARIES for dynamic library interposition
/// - Linux: LD_PRELOAD for shared library preloading
///
/// The shim maintains an internal FD table to track file descriptors across
/// dup/fork operations and captures stdout/stderr writes from child processes.
#[cfg(target_os = "macos")]
pub mod platform;

#[cfg(target_os = "linux")]
pub mod platform;

#[cfg(target_os = "windows")]
pub mod platform;

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub use platform::*;

#[cfg(target_os = "windows")]
pub use platform::*;

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
mod unsupported;

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
pub use unsupported::*;

/// Hook-safe I/O implementation
#[cfg(target_os = "macos")]
pub mod hook_safe_io;

/// The `auto_background` takeover's spawn-time interposition: an agent's
/// command spawn rewritten into `ah-command-relay` (Agent Notification Channel
/// M11 phase 2b).
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub mod command_relay;
/// The exec-time veto: the last moment at which a destructive command can
/// still be stopped (Agent Safety Prompts M-S2).
/// @spec specs/Agent-Safety-Prompts.md § "Exec-time veto"
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub mod exec_veto;

// What a veto-armed exec hook knows about the image it starts (Linux)
#[cfg(target_os = "linux")]
pub mod image_judge;

/// Process-scoped TCP connect redirection.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub mod net_redirect;
/// Passthrough recorder rewrite helpers (shim-side).
///
/// Uses the POSIX `environ` symbol (via `extern "C" static mut environ`) to
/// read the ambient process environment when `envp` is null; MSVC's C runtime
/// doesn't export a plain `environ` symbol, and the same interception hooks
/// (execve/posix_spawn) don't have Windows equivalents. Gate the module to
/// unix so the Windows build links. It is only referenced from `posix`
/// (also unix-gated) and from unix-only platform modules.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub mod passthrough;
/// Shared POSIX functionality
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub mod posix;
/// The directory a posix_spawn child runs in (Linux).
#[cfg(target_os = "linux")]
pub mod spawn_chdir;

/// Core types and logic shared across platforms
pub mod core {
    use once_cell::sync::OnceCell;
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};
    use tracing::{debug, info};

    // One-time tracing subscriber initialization guard
    static TRACING_INIT: AtomicBool = AtomicBool::new(false);

    /// Environment variable names for configuration
    pub const ENV_SOCKET: &str = "AH_CMDTRACE_SOCKET";
    pub const ENV_LOG: &str = "AH_CMDTRACE_LOG";
    /// When set, the shim will not opt into stackable-hooks auto-propagation
    /// for indirect descendants. Combined with `HIDE_PRELOAD_SKIP_COUNT` this
    /// supports macOS scenarios where the shim must propagate through a
    /// bounded wrapper chain (Nix-installed agents are typically bash
    /// wrappers around the real agent) and then disappear before reaching
    /// system binaries (e.g. /bin/sh) that dyld cannot load the shim into.
    pub const ENV_DISABLE_AUTO_PROPAGATION: &str = "AH_CMDTRACE_DISABLE_AUTO_PROPAGATION";
    /// When set, the shim removes the platform preload variable
    /// (DYLD_INSERT_LIBRARIES / LD_PRELOAD) from its own process environment
    /// after initialization. Combined with `HIDE_PRELOAD_SKIP_COUNT` to
    /// defer the hide for N wrapper hops.
    pub const ENV_HIDE_PRELOAD: &str = "AH_CMDTRACE_HIDE_PRELOAD_ENV";
    /// Remaining wrapper hops before `ENV_HIDE_PRELOAD` takes effect.
    pub const ENV_HIDE_PRELOAD_SKIP_COUNT: &str = "AH_CMDTRACE_HIDE_PRELOAD_SKIP_COUNT";

    /// Stream type for captured output
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum StreamType {
        Stdout = 0,
        Stderr = 1,
    }

    /// Global state for the shim
    pub static SHIM_STATE: OnceCell<Mutex<ShimState>> = OnceCell::new();

    /// Current state of the shim
    #[derive(Debug, Clone, Default)]
    pub enum ShimState {
        /// Shim is disabled or not initialized
        #[default]
        Disabled,
        /// Shim is initialized and ready
        Ready {
            socket_path: String,
            log_enabled: bool,
            fd_table: HashMap<i32, StreamType>,
        },
        /// Shim encountered an error during initialization
        Error(String),
    }

    /// Get or initialize the shim state (thread-safe lazy initialization)
    pub fn get_or_initialize_shim_state() -> Option<&'static Mutex<ShimState>> {
        // Use get_or_init for thread-safe lazy initialization
        Some(SHIM_STATE.get_or_init(|| Mutex::new(initialize_shim_state())))
    }
    /// Initialize the shim state from environment variables
    pub fn initialize_shim_state() -> ShimState {
        // Only install the stderr tracing subscriber when logging is explicitly
        // enabled (AH_CMDTRACE_LOG not "0"/"false"). The shim is LD_PRELOADed into
        // agents — including cursor's connect-redirect MITM two-hop — so an
        // unconditional stderr subscriber spams INFO logs onto the agent's PTY and
        // corrupts native-TUI recorder captures (the root cause behind amp needing
        // `--no-monitoring` and cursor's native-TUI approval dialog not rendering
        // under the recorder). Default (env unset) stays enabled → unchanged; only
        // an explicit AH_CMDTRACE_LOG=0 (set by the native-TUI harness) silences it.
        let tracing_wanted = std::env::var(ENV_LOG)
            .map(|v| v != "0" && v.to_lowercase() != "false")
            .unwrap_or(true);
        if tracing_wanted
            && !TRACING_INIT.load(Ordering::Relaxed)
            && tracing_subscriber::fmt().with_writer(std::io::stderr).try_init().is_ok()
        {
            TRACING_INIT.store(true, Ordering::Relaxed);
        }
        debug!("Initializing shim state");
        debug!(
            socket = ?std::env::var(ENV_SOCKET),
            log = ?std::env::var(ENV_LOG),
            "Environment variables"
        );

        let socket_path = match std::env::var(ENV_SOCKET) {
            Ok(path) if !path.is_empty() => {
                info!(socket_path = %path, "Socket path configured");
                path
            }
            _ => {
                // Socket not configured - gracefully disable the shim (safe default)
                // This allows the shim to be injected without causing errors when
                // no command trace recorder is running.
                info!("Socket path not set or empty - disabling shim (safe default)");
                return ShimState::Disabled;
            }
        };

        let log_enabled = std::env::var(ENV_LOG)
            .map(|v| v != "0" && v.to_lowercase() != "false")
            .unwrap_or(true); // Default to logging enabled

        info!(log_enabled, "Shim logging configuration resolved");
        info!("Shim Ready state established");

        let mut fd_table = HashMap::new();
        fd_table.insert(1, StreamType::Stdout);
        fd_table.insert(2, StreamType::Stderr);

        ShimState::Ready {
            socket_path,
            log_enabled,
            fd_table,
        }
    }

    /// Log a message if logging is enabled
    pub fn log_message(state: &ShimState, message: &str) {
        if let ShimState::Ready {
            log_enabled: true, ..
        } = state
        {
            info!(message, "shim log message");
        }
    }

    /// Result of computing per-process init decisions. Used by every
    /// platform's `initialize_shim` ctor so the enable/propagate logic stays
    /// consistent across Linux, macOS, and Windows.
    #[derive(Debug, Clone, Copy)]
    pub struct InitDecisions {
        /// Opt the shim into stackable-hooks auto-propagation for indirect
        /// descendants. When false, the shim still loads in the current
        /// process via the platform preload variable but does not re-inject
        /// itself into grandchildren via the exec/spawn hooks.
        pub auto_propagation: bool,
        /// Activate the full trace hooks (CommandStart/Chunk events). This
        /// requires a configured recorder socket, signalled by `state` being
        /// `Ready`.
        pub trace_hooks: bool,
        /// Activate connect(2) redirection hooks. True whenever the shim has
        /// trace hooks active OR `AH_CMDTRACE_CONNECT_REDIRECTS` is set, so
        /// the shim can participate in transparent MITM capture even without
        /// a recorder.
        pub connect_redirect_hooks: bool,
        /// Remove the platform preload variable from this process's
        /// environment after init. Computed from `ENV_HIDE_PRELOAD` and
        /// `ENV_HIDE_PRELOAD_SKIP_COUNT`.
        pub hide_preload: bool,
        /// Remaining wrapper hops before `hide_preload` would take effect.
        /// When > 0, the shim should decrement and write back the env var
        /// rather than removing the preload variable.
        pub hide_preload_skip_count: usize,
    }

    fn preload_hide_skip_count() -> usize {
        std::env::var(ENV_HIDE_PRELOAD_SKIP_COUNT)
            .ok()
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or(0)
    }

    fn connect_redirect_configured() -> bool {
        std::env::var("AH_CMDTRACE_CONNECT_REDIRECTS")
            .map(|value| !value.trim().is_empty())
            .unwrap_or(false)
    }

    /// Compute init decisions for the current process. The macOS-specific
    /// hide-preload skip-count semantics are honored here too so a single
    /// rule covers every platform: the shim opts into propagation unless it
    /// is the final hop in a bounded wrapper chain that explicitly disables
    /// it.
    pub fn compute_init_decisions(state: &ShimState) -> InitDecisions {
        let disable_flag_present = std::env::var_os(ENV_DISABLE_AUTO_PROPAGATION).is_some();
        let skip_count = preload_hide_skip_count();
        let auto_propagation = !disable_flag_present || skip_count > 0;
        let trace_hooks = matches!(state, ShimState::Ready { .. });
        let connect_redirect_hooks = trace_hooks || connect_redirect_configured();
        let hide_preload = std::env::var_os(ENV_HIDE_PRELOAD).is_some() && skip_count == 0;
        InitDecisions {
            auto_propagation,
            trace_hooks,
            connect_redirect_hooks,
            hide_preload,
            hide_preload_skip_count: skip_count,
        }
    }
}
