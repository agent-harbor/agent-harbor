// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Linux implementation using LD_PRELOAD with stackable-hooks

use crate::core::{self, ShimState};
use crate::posix;
use ctor::ctor;
use stackable_hooks::{disable_auto_propagation, enable_auto_propagation};
use tracing::info;

/// Detect whether the current process is a Node.js runtime. Identified by
/// reading `/proc/self/exe` and looking for a basename of `node` or
/// `nodejs` (and their `-versioned` Nix store variants). We deliberately
/// do not key off `argv[0]` because Node wrappers commonly rewrite it
/// (e.g. `npm` rewrites argv[0] to its own name even though the running
/// binary is `node`).
///
/// Why this matters: every observed shim/Node IPC pathology on Linux
/// (gemini-cli's `relaunchAppInChildProcess` dying with `write EPIPE`,
/// cursor-cli's analogous relaunch) has the same root cause — the shim
/// is loaded into a Node process whose libuv IPC fd handover races with
/// the shim's hook chain. The shim does not need its trace hooks active
/// inside Node at all: AHR event fusion observes Node's LLM traffic via
/// the TLS MITM observation path (see `AHR-Event-Fusion.md`'s
/// "Monitoring Modes and Capabilities"), and every subprocess the Node
/// agent spawns is a non-Node process (shell, jq, ripgrep, …) whose
/// shim load is harmless and traced normally. Suppressing trace hooks
/// in Node processes — while keeping auto-propagation on so the shim
/// continues to flow into grandchildren via `LD_PRELOAD` — preserves
/// every subprocess trace AHR fusion expects and removes the Node IPC
/// race entirely.
fn current_executable_is_node() -> bool {
    current_executable_basename().is_some_and(|name| is_node_basename(&name))
}

/// Basename of the image this process runs (`/proc/self/exe`).
fn current_executable_basename() -> Option<String> {
    let exe = std::fs::read_link("/proc/self/exe").ok()?;
    exe.file_name()?.to_str().map(str::to_owned)
}

/// Detect OpenSSH's pre-authentication child, `sshd-auth`.
///
/// OpenSSH 10 runs the unauthenticated half of a connection in this image,
/// which closes every descriptor above 2 and then installs a seccomp filter
/// that kills the process (SIGSYS) on any syscall it did not list. Anything
/// the shim does there that is not on that list ends the connection: at
/// `exit` it reconnected to the recorder (`getppid` to describe the process,
/// then `socket` and `connect`), and the client saw a reset. The shim cannot
/// ask whether a filter is installed without a syscall of its own (`prctl`
/// and `seccomp` are killed too), so it is silent in the image from the start
/// ([`crate::silence`]) and keeps propagating: the authenticated session
/// (`sshd-session`) and the commands it starts are traced as usual.
///
/// An image that installs its filter through the C library's `prctl` needs no
/// name here: the `prctl` hook sees it.
fn current_executable_is_seccomp_sandboxed() -> bool {
    current_executable_basename().is_some_and(|name| is_seccomp_sandboxed_basename(&name))
}

/// Whether a process-image basename names a seccomp-sandboxed image the shim
/// must not act in (see [`current_executable_is_seccomp_sandboxed`]). Exact
/// match: `sshd-session` and `sshd` are not sandboxed this way.
fn is_seccomp_sandboxed_basename(name: &str) -> bool {
    name == "sshd-auth"
}

/// Decide whether a process-image basename names a Node.js runtime.
///
/// Matches plain `node` / `nodejs`, dashed variants used by some
/// distributions and Nix derivations (`node-22`, `nodejs-22.22.1`),
/// and version-suffixed forms with no separator (`node22`,
/// `nodejs22.13.0`). The trailing tail after the prefix is required to
/// start with a digit, a dot, a dash, or be empty -- this rejects
/// false positives like `nodemon`, `node_modules`, `nodely`, etc.
fn is_node_basename(name: &str) -> bool {
    let suffix = if let Some(rest) = name.strip_prefix("nodejs") {
        rest
    } else if let Some(rest) = name.strip_prefix("node") {
        rest
    } else {
        return false;
    };
    if suffix.is_empty() {
        return true;
    }
    let first = suffix.as_bytes()[0];
    first.is_ascii_digit() || first == b'.' || first == b'-'
}

#[cfg(test)]
mod tests {
    use super::{is_node_basename, is_seccomp_sandboxed_basename};

    #[test]
    fn recognises_the_openssh_preauth_child_only() {
        assert!(is_seccomp_sandboxed_basename("sshd-auth"));
        for name in ["sshd", "sshd-session", "sshd-auth2", "my-sshd-auth", ""] {
            assert!(
                !is_seccomp_sandboxed_basename(name),
                "{name} must not be treated as the sandboxed image"
            );
        }
    }

    #[test]
    fn recognises_node_runtimes() {
        for name in [
            "node",
            "nodejs",
            "node-22",
            "node-22.13.0",
            "nodejs-22.22.1",
            "node22",
            "nodejs22",
            "node24.0.0",
            "node.exe",
        ] {
            assert!(is_node_basename(name), "{name} should be detected as Node");
        }
    }

    #[test]
    fn rejects_non_node_basenames() {
        for name in [
            "nodemon",
            "nodelyzer",
            "node_modules",
            "claude",
            "codex",
            "bash",
            "python",
            "",
        ] {
            assert!(
                !is_node_basename(name),
                "{name} must not be detected as Node"
            );
        }
    }
}

/// Whether `/proc/self/exe` names a recognised Linux ptrace or
/// binary-instrumentation debugger (`specs/Command-Execution-Tracing.md` § 10a).
fn current_executable_is_ptrace_debugger() -> bool {
    current_executable_basename().is_some_and(|name| {
        stackable_hooks::auto_propagation::is_ptrace_debugger_basename(name.as_bytes())
    })
}

/// Initialize the shim on library load.
///
/// Mirrors the macOS init flow so the three modes (full tracing, connect
/// redirection only, propagation only) behave identically on every platform.
/// See `core::compute_init_decisions` for the decision rules.
///
/// Node processes are handled specially: we still register the propagation
/// node (so the shim continues to flow through `LD_PRELOAD` to every
/// non-Node grandchild and AHR command-trace coverage is preserved) and
/// still enable stackable-hooks auto-propagation, but we keep the shim's
/// own state in `Disabled` so the trace hooks short-circuit before touching
/// recorder I/O. This avoids the early-init race between the shim's
/// AF_UNIX client connect and Node's IPC channel handshake that causes
/// gemini-cli's `relaunchAppInChildProcess` to die with `write EPIPE`.
#[ctor]
fn initialize_shim() {
    // Before anything can exec — and while this process is the image the
    // loader started, since the first exec hook to ask may run in a child
    // forked from a multithreaded process, which must not initialise anything
    // (`crate::fork_window`) — latch the veto's configuration and declare
    // what every child inherits whatever environment its exec is given — the
    // veto set pinned while armed, the trace endpoint restored when a caller
    // removed or emptied it (specs/Command-Execution-Tracing.md § 8).
    crate::exec_veto::latch();
    crate::net_redirect::latch_config();
    stackable_hooks::declare_overridable(&[core::ENV_SOCKET]);

    // Trace-only debugger pass-through (`specs/Command-Execution-Tracing.md` § 10a):
    // only when this session's recorded policy has NO exec veto armed
    // AND `/proc/self/exe` names a recognised ptrace/instrumentation debugger.
    // Pass-through follows recorded session policy only; child environment
    // variables are not consulted. Remove ONLY this shim's own entry from
    // `LD_PRELOAD` (preserving any co-loaded isolation shim) so the debugger's
    // recorded tracees do not load the command-trace shim either.
    if crate::exec_veto::config().is_none() && current_executable_is_ptrace_debugger() {
        remove_own_shim_from_ld_preload_env();
        core::enable_zero_syscall_passthrough();
        core::install_shim_state(ShimState::Disabled);
        disable_auto_propagation();
        stackable_hooks::bypass_propagation_hooks_in_process();
        return;
    }

    let is_node = current_executable_is_node();
    let is_sandboxed = current_executable_is_seccomp_sandboxed();
    if is_sandboxed {
        crate::silence::begin();
    }
    let state = if is_node || is_sandboxed {
        // The shim deliberately stays inert (state = Disabled) inside Node
        // processes: trace hooks remain installed but every callback
        // short-circuits before touching recorder I/O. See
        // `current_executable_is_node` for the rationale (IPC race
        // avoidance + AHR coverage via TLS MITM).
        ShimState::Disabled
    } else {
        core::initialize_shim_state()
    };
    core::install_shim_state(state.clone());

    // Always honour auto-propagation, including inside Node processes:
    // every subprocess Node spawns is a non-Node tool (shell, jq, …)
    // whose shim load is safe and which AHR command-trace fusion expects
    // to see. This is the load-bearing difference vs. the previous
    // `stackable_hooks_disable_auto_propagation` call in llm-api-proxy,
    // which stripped the shim from the entire subtree.
    let decisions = core::compute_init_decisions(&state);
    // A veto-armed process propagates whatever the wrapper-chain switch
    // says: a child without the shim would meet no veto
    // (Command-Execution-Tracing.md § 8).
    if decisions.auto_propagation || crate::exec_veto::config().is_some() {
        enable_auto_propagation();
    } else {
        disable_auto_propagation();
    }

    // A child may leave the session by carrying the marker only where no exec
    // veto is configured: with one, every child must meet the hooks.
    if crate::exec_veto::config().is_none() {
        stackable_hooks::auto_propagation::honour_leave_marker();
    }

    if is_sandboxed {
        // No recorder I/O and no self-report: the image's seccomp filter
        // kills the process on a syscall it did not list.
        info!("Shim suppressed inside a seccomp-sandboxed image; propagation kept on");
    } else if is_node {
        // Trace hooks are installed but inert because state is `Disabled`.
        // Do not call `initialize_client`: opening the AF_UNIX socket to
        // the recorder during ctor is one of the operations that races
        // with Node's IPC channel setup on Linux.
        info!(
            "Shim suppressed inside Node runtime (LLM traffic captured via TLS MITM); propagation kept on"
        );
    } else if decisions.trace_hooks {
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

/// Remove ONLY this shim's own entry from `LD_PRELOAD` (preserving every
/// other preloaded library such as an isolation shim). The shim remains
/// mapped in this process; the environment update affects only descendants
/// spawned via `exec*` from here forward.
pub(crate) fn remove_own_shim_from_ld_preload_env() {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    use std::os::unix::fs::MetadataExt;

    let Some(current) = std::env::var_os("LD_PRELOAD") else {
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
        .split(|&b| b == b':' || b == b' ')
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
        std::env::remove_var("LD_PRELOAD");
    } else {
        let mut joined = Vec::new();
        for (i, part) in kept.iter().enumerate() {
            if i > 0 {
                joined.push(b':');
            }
            joined.extend_from_slice(part);
        }
        std::env::set_var("LD_PRELOAD", std::ffi::OsString::from_vec(joined));
    }
}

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
        remove_own_shim_from_ld_preload_env();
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
