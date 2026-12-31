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

/// `close_range`/`closefrom` for the hooks when the C library has neither.
#[cfg(target_os = "linux")]
mod fd_range_close;
/// The window between `fork` and `exec`: knowing a hook runs there, and
/// reading the environment without the standard library's lock.
/// @spec specs/Command-Execution-Tracing.md § "1. Self-Reporting Shim Initialization"
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) mod fork_window;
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
/// Leaving a recorder alone that did not answer in time.
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod recorder_pause;
/// Lock-free, allocation-free state for the hooks that may run inside a
/// signal handler (the wait family, `_exit`).
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod signal_safe;
/// Whether the recording hooks must make no syscall of their own.
/// @spec specs/Command-Execution-Tracing.md § "10. Images that run under a seccomp filter (Linux)"
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) mod silence;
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

    /// Room the stdout/stderr descriptor table is created with. The `dup`
    /// family's hooks, which may run in a signal handler, add an entry only
    /// while that needs no allocation (specs/Command-Execution-Tracing.md
    /// § "9. Signal-context safety").
    pub const FD_TABLE_CAPACITY: usize = 64;

    /// Stream type for captured output
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum StreamType {
        Stdout = 0,
        Stderr = 1,
    }

    /// Global state for the shim.
    ///
    /// Installed only through [`get_or_initialize_shim_state`] and
    /// [`install_shim_state`], which publish its socket path.
    static SHIM_STATE: OnceCell<Mutex<ShimState>> = OnceCell::new();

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

    /// The recorder's socket path of a Ready shim, set once with the state
    /// and never changed, so it is read without the state mutex (see
    /// [`ready_socket_path`]).
    static READY_SOCKET_PATH: OnceCell<String> = OnceCell::new();

    /// Lock-free pass-through switch latched in the Linux constructor when
    /// running inside a recognised ptrace/instrumentation debugger under a
    /// trace-only session policy (no exec veto armed;
    /// `specs/Command-Execution-Tracing.md` § 10a). Checked at the top of
    /// exec/fork/write/exit trace hooks with a single relaxed atomic load so
    /// the debugger's pre-`execve` child performs no extraneous recorder I/O
    /// or `getcwd` calls.
    #[cfg(target_os = "linux")]
    static ZERO_SYSCALL_PASSTHROUGH: AtomicBool = AtomicBool::new(false);

    /// Permanently enable pass-through for the current process, refusing to
    /// enable it whenever the exec-time veto is armed in recorded session
    /// policy (defense-in-depth gate; `specs/Command-Execution-Tracing.md` § 10a).
    #[cfg(target_os = "linux")]
    pub fn enable_zero_syscall_passthrough() {
        if crate::exec_veto::config().is_some() || stackable_hooks::latched_env::armed() {
            return;
        }
        ZERO_SYSCALL_PASSTHROUGH.store(true, Ordering::Release);
    }

    /// Whether exec/fork/write/exit trace hooks must immediately forward to
    /// `call_next!` without recorder I/O, `getcwd`, locks, or allocations.
    #[cfg(target_os = "linux")]
    #[inline(always)]
    pub fn zero_syscall_passthrough() -> bool {
        ZERO_SYSCALL_PASSTHROUGH.load(Ordering::Relaxed)
    }

    /// Get or initialize the shim state (thread-safe lazy initialization)
    pub fn get_or_initialize_shim_state() -> Option<&'static Mutex<ShimState>> {
        #[cfg(target_os = "linux")]
        if zero_syscall_passthrough() {
            return None;
        }
        // Use get_or_init for thread-safe lazy initialization
        Some(SHIM_STATE.get_or_init(|| shim_state_cell(initialize_shim_state())))
    }

    /// Install `state` as the shim state, unless one is installed already
    /// (the platform initializers call this).
    pub fn install_shim_state(state: ShimState) {
        // `get_or_init`, not `set`: the path is published only by the
        // initialization that wins, so it is always the installed state's.
        SHIM_STATE.get_or_init(|| shim_state_cell(state));
    }

    /// `state` in the mutex [`SHIM_STATE`] holds, its socket path published
    /// for [`ready_socket_path`] first. Every way of installing the state
    /// goes through here, inside the `OnceCell` initialization that installs
    /// it, so the path is published exactly when a Ready state is, before any
    /// reader that has seen [`SHIM_STATE`] initialized (its release/acquire
    /// ordering) looks for it.
    fn shim_state_cell(state: ShimState) -> Mutex<ShimState> {
        if let ShimState::Ready { socket_path, .. } = &state {
            let _ = READY_SOCKET_PATH.set(socket_path.clone());
        }
        Mutex::new(state)
    }

    /// The recorder's socket path, or `None` when the shim is not Ready.
    ///
    /// Read without the state mutex, which guards the stdout/stderr map: the
    /// `fork` hook holds that mutex across the real `fork`, which in a large
    /// multithreaded process on a loaded host can take longer than any
    /// bounded wait for it, so a connection that needed the lock to learn
    /// where to connect was skipped and its events lost
    /// (specs/Command-Execution-Tracing.md § "1. Self-Reporting Shim
    /// Initialization").
    pub fn ready_socket_path() -> Option<&'static str> {
        get_or_initialize_shim_state()?;
        READY_SOCKET_PATH.get().map(String::as_str)
    }

    /// Whether the value of [`ENV_LOG`] (`None` when unset) asks for the
    /// shim's diagnostics: only an explicit `1`, `true`, `yes` or `on`
    /// (any case) does.
    ///
    /// The shim writes them to the standard error of the process it is
    /// loaded into, which belongs to that process: an agent's, whose one-shot
    /// answer is its caller's result, and every process the shim propagates
    /// to, including those that never saw a recorder. So an unset, empty or
    /// unrecognised value means silence (specs/Command-Execution-Tracing.md
    /// § Operational Considerations: "all instrumentation remains silent by
    /// default"; specs/LLM-Request-Capture.md). The interpose-hook layer's own
    /// `STACKABLE_HOOKS_LOG` is read by `stackable-hooks` and is likewise off
    /// unless set to `1`.
    pub fn logging_requested(value: Option<&str>) -> bool {
        value.is_some_and(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
    }

    /// Initialize the shim state from environment variables
    pub fn initialize_shim_state() -> ShimState {
        // Install the stderr tracing subscriber only when the shim's log was
        // asked for (`logging_requested`). The shim is LD_PRELOADed into
        // agents — including cursor's connect-redirect MITM two-hop — and
        // propagates to their descendants, so a subscriber installed by
        // default writes INFO lines into the agent's PTY, a one-shot agent's
        // answer, and the stderr of every tool it runs.
        let tracing_wanted = logging_requested(std::env::var(ENV_LOG).ok().as_deref());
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

        let log_enabled = logging_requested(std::env::var(ENV_LOG).ok().as_deref());

        info!(log_enabled, "Shim logging configuration resolved");
        info!("Shim Ready state established");

        let mut fd_table = HashMap::with_capacity(FD_TABLE_CAPACITY);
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
        /// trace hooks active OR `AH_CMDTRACE_CONNECT_REDIRECTS` or
        /// `AH_CMDTRACE_CONNECT_REDIRECT_HOSTS` is set, so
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

    /// Literal or host redirect rules are set (`net_redirect`).
    fn connect_redirect_configured() -> bool {
        [
            "AH_CMDTRACE_CONNECT_REDIRECTS",
            "AH_CMDTRACE_CONNECT_REDIRECT_HOSTS",
        ]
        .into_iter()
        .any(|name| std::env::var(name).is_ok_and(|value| !value.trim().is_empty()))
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

#[cfg(test)]
mod tests {
    use super::core::logging_requested;

    /// The variable that turns the shim's own propagation off is the one the
    /// propagation hooks read in a child's environment to leave it out of the
    /// session (`stackable_hooks::auto_propagation::LEAVE_MARKER`): one name,
    /// so a launcher that sets it in a child gets both. Where the hooks are
    /// built, as `stackable_hooks` gates `auto_propagation`.
    #[cfg(any(target_env = "gnu", target_os = "macos", target_os = "ios"))]
    #[test]
    fn the_disable_variable_is_the_hooks_leave_marker() {
        assert_eq!(
            super::core::ENV_DISABLE_AUTO_PROPAGATION,
            stackable_hooks::auto_propagation::LEAVE_MARKER
        );
    }

    /// The shim is loaded into agents whose stdout and stderr are their
    /// callers' results, so its diagnostics stay silent unless the operator
    /// asked for them (specs/Command-Execution-Tracing.md, "all
    /// instrumentation remains silent by default").
    #[test]
    fn shim_logging_is_silent_unless_asked_for() {
        for silent in [
            None,
            Some(""),
            Some("0"),
            Some("false"),
            Some("FALSE"),
            Some("no"),
        ] {
            assert!(
                !logging_requested(silent),
                "{silent:?} must keep the shim silent"
            );
        }
        for asked in [
            Some("1"),
            Some("true"),
            Some("TRUE"),
            Some("yes"),
            Some(" on "),
        ] {
            assert!(
                logging_requested(asked),
                "{asked:?} asks for the shim's log"
            );
        }
    }

    /// Defense-in-depth (§ 10a): calling `enable_zero_syscall_passthrough` when
    /// session policy is armed must not latch pass-through.
    #[cfg(target_os = "linux")]
    #[test]
    fn passthrough_setter_refuses_when_latched_policy_is_armed() {
        stackable_hooks::latched_env::declare_pinned_group(&["AH_PASSTHROUGH_ARMED_TEST"], true);
        assert!(stackable_hooks::latched_env::armed());
        super::core::enable_zero_syscall_passthrough();
        assert!(
            !super::core::zero_syscall_passthrough(),
            "passthrough must not latch when policy is armed"
        );
    }
}
