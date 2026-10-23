// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared POSIX functionality for command trace interposition

#![allow(clippy::too_many_arguments)] // libc interpose signatures exceed clippy thresholds

use crate::command_relay::{RelayConfig, spawner};
use crate::core::{self, ShimState};
#[cfg(target_os = "macos")]
use crate::hook_safe_io::HookSafeIO;
use crate::passthrough::{EnvBuffers, PassthroughConfig, RewriteBuffers, SudoInterceptConfig};
use ah_command_trace_client::{ClientConfig, CommandTraceClient};
use ah_command_trace_proto::{
    CommandChunk, CommandEnd, CommandStart, UNATTRIBUTED_COMMAND_ID, command_id_for_pid,
};
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{CStr, OsString, c_void};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::SystemTime;

/// Concrete `SocketIO` implementation the shim uses on this platform.
///
/// macOS uses a direct-`libc::write` adapter so the trace path stays inside
/// the hook-safe set of syscalls. Other Unixes use the stock client IO.
#[cfg(target_os = "macos")]
type ShimIO = HookSafeIO;
#[cfg(not(target_os = "macos"))]
type ShimIO = ah_command_trace_client::io_trait::StandardIO;

pub(crate) fn make_shim_io() -> ShimIO {
    #[cfg(target_os = "macos")]
    {
        HookSafeIO
    }
    #[cfg(not(target_os = "macos"))]
    {
        ah_command_trace_client::io_trait::StandardIO
    }
}

extern "C" {
    static mut environ: *mut *mut libc::c_char;
}

// Macro to convert i32 to usize only on macOS to avoid unnecessary conversion warnings on Linux
#[cfg(target_os = "macos")]
macro_rules! macos_i32_to_usize {
    ($expr:expr) => {
        $expr as usize
    };
}

#[cfg(not(target_os = "macos"))]
macro_rules! macos_i32_to_usize {
    ($expr:expr) => {
        $expr
    };
}

thread_local! {
    static IN_TRACE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };

    /// Per-thread connection to the command trace server.
    ///
    /// The shim deliberately avoids a process-wide `static Mutex<Option<
    /// CommandTraceClient<...>>>`. Two hazards motivate that:
    ///
    /// 1. **Fork-mutex deadlock.** Any thread holding such a mutex at the
    ///    moment of `fork()` leaves the child with a `pthread_mutex_t`
    ///    that is locked but ownerless. The child blocks forever on the
    ///    next `lock()`. A `thread_local` has no shared state to inherit
    ///    in a hazardous way: only the forking thread's slot survives
    ///    into the child, and we re-establish it on the next access by
    ///    detecting the PID mismatch.
    /// 2. **Concurrent-writer framing corruption.** The wire protocol is
    ///    `[u32 len][N body bytes]` over `AF_UNIX SOCK_STREAM`. The
    ///    kernel does not atomically deliver multi-byte writes from
    ///    concurrent writers on a stream socket; framing would interleave
    ///    without serialization. One connection per thread means exactly
    ///    one writer per fd, so serialization is implicit.
    static CLIENT: RefCell<ThreadClient> = const {
        RefCell::new(ThreadClient { owner_pid: 0, client: None })
    };
}

struct ThreadClient {
    /// PID of the process that opened `client`. Zero before first use.
    /// If `getpid()` ever differs from this value we are in a forked
    /// child: the fd inside `client` is shared with the parent and unsafe
    /// to write to, so we drop it and reconnect from scratch.
    owner_pid: u32,
    client: Option<CommandTraceClient<ShimIO>>,
}

/// PID of the process that already self-reported. Lets us send exactly
/// one self-`CommandStart` per process even though every thread maintains
/// its own connection. After fork the inherited value is the parent's pid,
/// so the first child thread loses the equality check and self-reports for
/// the child.
static SELF_REPORTED_PID: AtomicU32 = AtomicU32::new(0);

pub(crate) struct TraceGuard;

impl TraceGuard {
    pub(crate) fn try_enter() -> Option<Self> {
        // `try_with` instead of `with`: during thread shutdown the TLS slot
        // may already be destroyed. A hook firing then (e.g. from a
        // destructor that writes to stderr) would otherwise panic with
        // AccessError. `try_with` returns Err and we just fail open.
        let already_in_trace = IN_TRACE.try_with(|c| c.get()).unwrap_or(true);
        if already_in_trace {
            return None;
        }
        if IN_TRACE.try_with(|c| c.set(true)).is_err() {
            return None;
        }
        Some(Self)
    }
}

impl Drop for TraceGuard {
    fn drop(&mut self) {
        // Same reasoning as `try_enter`: ignore TLS-destroyed errors here so
        // a hook firing on a dying thread does not panic during unwind.
        let _ = IN_TRACE.try_with(|c| c.set(false));
    }
}

/// Tracks spawned child processes for CommandEnd event correlation.
///
/// Maps child PID to the timestamp (in nanoseconds since Unix epoch) when
/// the process was spawned. This is used to calculate duration when the
/// process exits.
///
/// Access always goes through `try_lock` so a fork-inherited locked state
/// fails open instead of deadlocking. The data is diagnostic — losing the
/// occasional duration is acceptable; permanently blocking the shim is not.
static SPAWNED_CHILDREN: Mutex<Option<HashMap<libc::pid_t, u64>>> = Mutex::new(None);

/// Read `socket_path` from the shim state. Uses `try_lock` so a fork-
/// inherited locked state on the shim-state mutex cannot stall us; returns
/// `None` if the shim is not Ready or the lock cannot be acquired.
fn shim_socket_path() -> Option<String> {
    let state_mutex = crate::core::get_or_initialize_shim_state()?;
    let state = state_mutex.try_lock().ok()?;
    if let ShimState::Ready { socket_path, .. } = &*state {
        Some(socket_path.clone())
    } else {
        None
    }
}

/// Look up the stream type (stdout/stderr) for an fd. Returns `None` when
/// the fd is not traced or the shim is not Ready.
fn lookup_fd_stream(fd: i32) -> Option<crate::core::StreamType> {
    let state_mutex = crate::core::get_or_initialize_shim_state()?;
    let state = state_mutex.try_lock().ok()?;
    if let ShimState::Ready { fd_table, .. } = &*state {
        fd_table.get(&fd).copied()
    } else {
        None
    }
}

/// Snapshot a clone of the current shim state for diagnostic
/// `log_message` calls. Returns `None` when the state isn't accessible.
fn current_shim_state() -> Option<ShimState> {
    let state_mutex = crate::core::get_or_initialize_shim_state()?;
    let state = state_mutex.try_lock().ok()?;
    Some(state.clone())
}

/// Run `f` with this thread's connected client, establishing the
/// connection lazily on first use and after fork. No-ops (instead of
/// recursing or blocking) when the trace path is re-entered through our
/// own hooked syscalls, when the shim is not Ready, or when the
/// connection cannot be established.
fn with_client<F>(f: F)
where
    F: FnOnce(&mut CommandTraceClient<ShimIO>),
{
    // Recursion guard. Inner writes go through libc::write which is
    // hooked; without this every trace event would recurse infinitely.
    let _trace_guard = match TraceGuard::try_enter() {
        Some(g) => g,
        None => return,
    };

    // `try_with` instead of `with`: during thread shutdown the CLIENT
    // slot may already be destroyed, in which case any access panics with
    // AccessError. We treat that as "no client available" and fail open.
    let _ = CLIENT.try_with(|cell| {
        // If this thread is already inside the borrow further up the stack
        // (recursive call we didn't catch via TraceGuard for some reason),
        // bail rather than panicking on RefCell re-borrow.
        let mut tc = match cell.try_borrow_mut() {
            Ok(tc) => tc,
            Err(_) => return,
        };

        // Detect post-fork. The inherited fd is shared with the parent;
        // writing to it would interleave with the parent's traffic at byte
        // granularity and corrupt the framed protocol. Dropping the client
        // closes the child's copy of the fd; the parent's fd is unaffected.
        let me = unsafe { libc::getpid() } as u32;
        if tc.owner_pid != me {
            tc.client = None;
            tc.owner_pid = me;
        }

        if tc.client.is_none() {
            let socket_path = match shim_socket_path() {
                Some(p) => p,
                None => return,
            };
            let config =
                match ClientConfig::builder("ah-command-trace-shim", env!("CARGO_PKG_VERSION"))
                    .build()
                {
                    Ok(c) => c,
                    Err(_) => return,
                };
            let mut client =
                match CommandTraceClient::connect(Path::new(&socket_path), &config, make_shim_io())
                {
                    Ok(c) => c,
                    Err(e) => {
                        if let Some(state) = current_shim_state() {
                            core::log_message(
                                &state,
                                &format!("Connection attempt failed (will retry): {}", e),
                            );
                        }
                        return;
                    }
                };

            // Self-report exactly once per process. Loser of the CAS
            // observes its own pid and skips. After fork, the inherited
            // value is the parent's pid: the first child thread that
            // reaches here swaps to its own pid and self-reports.
            let prev = SELF_REPORTED_PID.swap(me, Ordering::Relaxed);
            if prev != me {
                if let Err(e) = client.send_command_start(build_self_command_start()) {
                    if let Some(state) = current_shim_state() {
                        core::log_message(
                            &state,
                            &format!("Failed to self-report CommandStart: {}", e),
                        );
                    }
                }
            }

            if let Some(state) = current_shim_state() {
                core::log_message(&state, "Command trace client initialized (self-reported)");
            }
            tc.client = Some(client);
        }

        if let Some(client) = tc.client.as_mut() {
            f(client);
        }
    });
}

/// Register a spawned child process for later CommandEnd tracking.
///
/// Called from posix_spawn/posix_spawnp hooks after a successful spawn.
fn register_spawned_child(pid: libc::pid_t) {
    let start_time_ns = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64;

    if let Ok(mut guard) = SPAWNED_CHILDREN.try_lock() {
        let map = guard.get_or_insert_with(HashMap::new);
        map.insert(pid, start_time_ns);
    }
}

/// Unregister a spawned child and return its start time if it was tracked.
///
/// Called from wait/waitpid hooks when a child process exits.
fn unregister_spawned_child(pid: libc::pid_t) -> Option<u64> {
    if let Ok(mut guard) = SPAWNED_CHILDREN.try_lock() {
        if let Some(map) = guard.as_mut() {
            return map.remove(&pid);
        }
    }
    None
}

/// Eagerly establish the calling thread's connection to the trace server.
///
/// Called from platform init paths so the first hook event has a warm
/// socket. Per-thread design means other threads will still lazily
/// connect on their first hook call.
pub fn initialize_client() -> Result<(), Box<dyn std::error::Error>> {
    with_client(|_| ());
    Ok(())
}

/// Send a CommandStart message, establishing the per-thread connection
/// if needed.
pub fn send_command_start(
    pid: u32,
    ppid: u32,
    executable: &[u8],
    args: Vec<Vec<u8>>,
    env: Vec<Vec<u8>>,
    cwd: Vec<u8>,
) {
    with_client(|client| {
        let start_time_ns = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u64;

        let command_start = CommandStart {
            command_id: command_id_for_pid(pid),
            pid,
            ppid,
            cwd,
            executable: executable.to_vec(),
            args,
            env,
            start_time_ns,
        };

        let _ = client.send_command_start(command_start);
    });
}

/// Send a CommandChunk message for output captured on `fd`.
pub fn send_command_chunk(fd: i32, data: &[u8]) {
    let Some(stream_type) = lookup_fd_stream(fd) else {
        return;
    };

    with_client(|client| {
        let timestamp_ns = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u64;

        let chunk = CommandChunk {
            // The writer is this process: its output is attributed to it.
            command_id: command_id_for_pid(std::process::id()),
            stream_type: stream_type as u8,
            sequence_no: 0,
            data: data.to_vec(),
            pty_offset: None,
            timestamp_ns,
        };

        if let Err(e) = client.send_command_chunk(chunk) {
            let msg = format!(
                "[ah-command-trace-shim] Failed to send CommandChunk: {}\n",
                e
            );
            // SAFETY: write to stderr fd. The recursion guard around
            // with_client suppresses our own write hook on this call.
            unsafe {
                libc::write(2, msg.as_ptr() as *const libc::c_void, msg.len());
            }
        }
    });
}

/// Send a CommandEnd message for a terminated child process.
///
/// Called from wait/waitpid/wait4 hooks when a child exits. Decodes the
/// wait status into exit code or termination signal; processes that were
/// merely stopped/continued are skipped (we only report terminal states).
///
/// # Arguments
///
/// * `pid` - The PID of the terminated child process.
/// * `status` - The wait status as returned by wait/waitpid.
/// * `start_time_ns` - Optional start time from our tracking. Unused on
///   the wire today; the server resolves CommandStart→CommandEnd by pid.
pub fn send_command_end(pid: libc::pid_t, status: libc::c_int, _start_time_ns: Option<u64>) {
    // Extract exit code or signal from wait status. Skip stopped/continued.
    let (exit_code, signal) = if libc::WIFEXITED(status) {
        (libc::WEXITSTATUS(status) as u32, 0u32)
    } else if libc::WIFSIGNALED(status) {
        (0u32, libc::WTERMSIG(status) as u32)
    } else {
        return;
    };

    with_client(|client| {
        let end_time_ns = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u64;

        let command_end = CommandEnd {
            // The message carries no pid; the id is what names the process
            // that ended (this process from an exit hook, the reaped child
            // from a wait hook).
            command_id: u32::try_from(pid).map_or(UNATTRIBUTED_COMMAND_ID, command_id_for_pid),
            exit_code,
            signal,
            end_time_ns,
        };

        if let Err(e) = client.send_command_end(command_end) {
            let msg = format!(
                "[ah-command-trace-shim] Failed to send CommandEnd for pid {}: {}\n",
                pid, e
            );
            unsafe {
                libc::write(2, msg.as_ptr() as *const libc::c_void, msg.len());
            }
        }
    });
}

/// Update FD mapping when a new FD is created from an old one
fn update_fd_mapping(oldfd: i32, newfd: i32) {
    if let Some(ref mut state_guard) =
        crate::core::get_or_initialize_shim_state().and_then(|s| s.lock().ok())
    {
        if let ShimState::Ready { fd_table, .. } = &mut **state_guard {
            if let Some(&stream_type) = fd_table.get(&oldfd) {
                fd_table.insert(newfd, stream_type);
            }
        }
    }
}

/// Remove FD mapping when FD is closed
fn remove_fd_mapping(fd: i32) {
    if let Some(ref mut state_guard) =
        crate::core::get_or_initialize_shim_state().and_then(|s| s.lock().ok())
    {
        if let ShimState::Ready { fd_table, .. } = &mut **state_guard {
            fd_table.remove(&fd);
        }
    }
}

/// Get current working directory as bytes
pub fn get_current_dir() -> Vec<u8> {
    std::env::current_dir()
        .ok()
        .map(|p| p.as_os_str().as_bytes().to_vec())
        .unwrap_or_else(|| b"<unknown>".to_vec())
}

fn build_self_command_start() -> CommandStart {
    let pid = std::process::id();
    let ppid = unsafe { libc::getppid() as u32 };
    let executable = get_current_executable();
    let args = collect_process_args();
    let env = collect_process_env();
    let cwd = get_current_dir();
    let start_time_ns = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64;

    CommandStart {
        command_id: command_id_for_pid(pid),
        pid,
        ppid,
        cwd,
        executable,
        args,
        env,
        start_time_ns,
    }
}

fn get_current_executable() -> Vec<u8> {
    std::env::current_exe()
        .ok()
        .map(|p| p.as_os_str().as_bytes().to_vec())
        .unwrap_or_else(|| b"<unknown>".to_vec())
}

fn collect_process_args() -> Vec<Vec<u8>> {
    std::env::args_os().map(|s| s.into_vec()).collect()
}

fn collect_process_env() -> Vec<Vec<u8>> {
    std::env::vars_os().map(|(key, value)| encode_env_var(key, value)).collect()
}

fn encode_env_var(key: OsString, value: OsString) -> Vec<u8> {
    let mut encoded = key.into_vec();
    encoded.push(b'=');
    encoded.extend(value.into_vec());
    encoded
}

/// Get environment variables as key=value pairs
pub fn get_environment() -> Vec<Vec<u8>> {
    std::env::vars().map(|(k, v)| format!("{}={}", k, v).into_bytes()).collect()
}

/// Extract command information from exec arguments
/// # Safety
///
/// The caller must ensure that:
/// - `path`, if non-null, points to a valid C string (NUL-terminated) for the executable path.
/// - `argv` is either NULL or points to a NULL-terminated array of pointers, each pointing to a
///   valid NUL-terminated C string. Iteration stops at the first NULL pointer.
/// - `envp` is either NULL or points to a NULL-terminated array of pointers, each pointing to a
///   valid NUL-terminated C string representing an environment variable in `KEY=VALUE` form.
/// - All pointers remain valid for the duration of this function call; they must not be freed or
///   modified concurrently.
/// - Memory referenced is readable; no mutable aliasing rules are violated.
///
/// Undefined behavior may occur if any pointer is invalid, not properly NUL-terminated, or if the
/// arrays are not terminated by a NULL pointer.
pub type ExtractedCommandInfoParts = (Vec<u8>, Vec<Vec<u8>>, Vec<Vec<u8>>, Vec<u8>);

/// Extract executable path, argv list, environment variables and current working directory.
///
/// # Safety
///
/// The caller must ensure that the raw C pointers provided obey the following:
/// - `path` if non-null points to a valid NUL-terminated C string.
/// - `argv` is NULL or a NULL-terminated array of pointers to valid NUL-terminated C strings.
/// - `envp` is NULL or a NULL-terminated array of pointers to valid NUL-terminated C strings of the form `KEY=VALUE`.
/// - All memory regions referenced remain readable for the duration of the call and are not concurrently mutated.
/// - Pointers must not be invalid or dangling; violating these rules results in undefined behavior.
pub unsafe fn extract_command_info(
    path: *const libc::c_char,
    argv: *const *mut libc::c_char,
    envp: *const *mut libc::c_char,
) -> ExtractedCommandInfoParts {
    let executable = if !path.is_null() {
        CStr::from_ptr(path).to_bytes().to_vec()
    } else {
        b"<null>".to_vec()
    };

    let mut args = Vec::new();
    if !argv.is_null() {
        let mut i = 0;
        loop {
            let arg_ptr = *argv.offset(i);
            if arg_ptr.is_null() {
                break;
            }
            let arg = CStr::from_ptr(arg_ptr).to_bytes().to_vec();
            args.push(arg);
            i += 1;
        }
    }

    let mut env = Vec::new();
    if !envp.is_null() {
        let mut i = 0;
        loop {
            let env_ptr = *envp.offset(i);
            if env_ptr.is_null() {
                break;
            }
            let env_var = CStr::from_ptr(env_ptr).to_bytes().to_vec();
            env.push(env_var);
            i += 1;
        }
    }

    let cwd = get_current_dir();

    (executable, args, env, cwd)
}

// Common POSIX hooks using stackable-hooks

stackable_hooks::hook! {
    unsafe fn fork() -> libc::pid_t => my_fork {
        // Post-fork mutex hygiene is handled by the `pthread_atfork` child
        // handler registered in `ensure_atfork_installed`: it resets the
        // inherited static mutexes to a fresh, unlocked state and stamps
        // the new owner PID. We deliberately do no extra work in the child
        // — any blocking lock there could deadlock on a mutex held by a
        // non-forking thread in the parent at the moment of fork().
        let pid = stackable_hooks::call_next!();
        // In the parent: the child is a process this one will reap, so its
        // end (and exit code) is reported from the wait hooks, as for a
        // `posix_spawn`ed child. That is the only report of it when the image
        // the child executes does not load the shim — a system shell on a
        // SIP-enabled Mac (dyld ignores `DYLD_*` there), or an image the
        // shim is withheld from — and the only way a command started with
        // fork+exec can be seen to end with its exit code.
        // `register_spawned_child` never blocks (`try_lock`).
        if pid > 0 {
            register_spawned_child(pid);
        }
        pid
    }
}

/// Helper: send a CommandStart event for an exec-family call.
///
/// Called BEFORE the real exec replaces the process image. On macOS,
/// shells and the C library use fork()+exec() rather than posix_spawn(),
/// so we must capture CommandStart here to match the behaviour on Linux
/// where glibc routes simple subprocess launches through posix_spawn().
///
/// # Safety
///
/// `exec_path`, `exec_argv` and `exec_envp` must satisfy the same
/// validity invariants as the libc exec functions they originate from.
unsafe fn emit_exec_command_start(
    exec_path: *const libc::c_char,
    exec_argv: *const *mut libc::c_char,
    exec_envp: *const *mut libc::c_char,
) {
    let (executable, args, env, cwd) =
        unsafe { extract_command_info(exec_path, exec_argv, exec_envp) };
    // In exec context the *current* process is the child (post-fork),
    // so its PID is the "child PID" that the trace server expects.
    let child_pid = std::process::id();
    let parent_pid = unsafe { libc::getppid() } as u32;
    send_command_start(child_pid, parent_pid, &executable, args, env, cwd);
}

/// Resolve the passthrough rewrite config for a `posix_spawn`/`posix_spawnp`
/// hook. Unlike the `execve` family, these hooks run in the long-lived PARENT
/// process. Under SSH-Remote-Sessions in-place routing
/// (`AH_REMOTE_COMMAND_EXEC_SOCKET` set) we must NOT consume the one-shot
/// `AH_CMDTRACE_PASSTHROUGH` marker here: an agent (e.g. codex) that spawns
/// every tool command via `posix_spawn` from the same parent would otherwise
/// lose passthrough after its first spawn, and later commands would run locally
/// instead of being rewritten and forwarded to the remote command-exec service.
/// Without remote routing the historical consuming behaviour is preserved
/// byte-for-byte. @spec specs/SSH-Remote-Sessions.md §4.5
fn passthrough_config_for_spawn() -> Option<PassthroughConfig> {
    if std::env::var_os("AH_REMOTE_COMMAND_EXEC_SOCKET").is_some() {
        PassthroughConfig::from_env_keep_marker()
    } else {
        PassthroughConfig::from_env()
    }
}

stackable_hooks::hook! {
    unsafe fn execve(path: *const libc::c_char, argv: *const *mut libc::c_char, envp: *const *mut libc::c_char) -> libc::c_int => my_execve {
        // The exec-time veto, before anything else this hook does: a
        // destructive-class command must not be rewritten, reported or
        // executed when the policy refuses it.
        // @spec specs/Agent-Safety-Prompts.md § "Exec-time veto"
        if unsafe { crate::exec_veto::refuse_before_exec(path, argv, crate::exec_veto::Lookup::AsGiven) } {
            return crate::exec_veto::eperm();
        }
        // Sudo-Broker M7: route an absolute-path/bare elevation binary to the broker.
        if let Some(scfg) = SudoInterceptConfig::from_env() {
            if let Some(buffers) = unsafe { scfg.rewrite(argv, envp) } {
                return stackable_hooks::call_next!(
                    scfg.broker_client.as_ptr(),
                    buffers.argv_ptr(),
                    buffers.env_ptr()
                );
            }
        }
        // Check passthrough mode (command recording)
        if let Some(cfg) = PassthroughConfig::from_env() {
            if let Some(buffers) = unsafe { cfg.rewrite(path, argv, envp) } {
                // Send CommandStart before exec replaces the process image
                unsafe { emit_exec_command_start(cfg.ah_path.as_ptr(), buffers.argv_ptr(), buffers.env_ptr()) };
                return stackable_hooks::call_next!(
                    cfg.ah_path.as_ptr(),
                    buffers.argv_ptr(),
                    buffers.env_ptr()
                );
            } else if let Some(env_buffers) = unsafe { cfg.env_without_rewrite_skip(envp) } {
                unsafe { emit_exec_command_start(path, argv, env_buffers.env_ptr()) };
                return stackable_hooks::call_next!(path, argv, env_buffers.env_ptr());
            }
        } else if let Some(relay) = RelayConfig::from_env() {
            // The takeover transport: an agent's command runs under the relay.
            if let Some(buffers) = unsafe { relay.rewrite(path, argv, envp, false, spawner(true)) } {
                unsafe { emit_exec_command_start(relay.relay().as_ptr(), buffers.argv_ptr(), buffers.env_ptr()) };
                return stackable_hooks::call_next!(
                    relay.relay().as_ptr(),
                    buffers.argv_ptr(),
                    buffers.env_ptr()
                );
            }
        }
        // Send CommandStart before exec replaces the process image
        unsafe { emit_exec_command_start(path, argv, envp) };
        // Note: SIP path rewriting is handled by stackable-hooks propagation layer
        stackable_hooks::call_next!(path, argv, envp)
    }
}

stackable_hooks::hook! {
    unsafe fn execvp(file: *const libc::c_char, argv: *const *mut libc::c_char) -> libc::c_int => my_execvp {
        // The exec-time veto, before anything else this hook does: a
        // destructive-class command must not be rewritten, reported or
        // executed when the policy refuses it.
        // @spec specs/Agent-Safety-Prompts.md § "Exec-time veto"
        if unsafe { crate::exec_veto::refuse_before_exec(file, argv, crate::exec_veto::Lookup::Search { shell_fallback: true }) } {
            return crate::exec_veto::eperm();
        }
        let envp_ptr = environ as *const *mut libc::c_char;
        // Sudo-Broker M7: route an absolute-path/bare elevation binary to the broker.
        if let Some(scfg) = SudoInterceptConfig::from_env() {
            if let Some(buffers) = unsafe { scfg.rewrite(argv, envp_ptr) } {
                return libc::execve(
                    scfg.broker_client.as_ptr(),
                    buffers.argv_ptr() as *const *const libc::c_char,
                    buffers.env_ptr() as *const *const libc::c_char,
                );
            }
        }
        // Check passthrough mode (command recording)
        if let Some(cfg) = PassthroughConfig::from_env() {
            if let Some(buffers) = unsafe { cfg.rewrite(file, argv, envp_ptr) } {
                unsafe { emit_exec_command_start(cfg.ah_path.as_ptr(), buffers.argv_ptr(), buffers.env_ptr()) };
                return libc::execve(
                    cfg.ah_path.as_ptr(),
                    buffers.argv_ptr() as *const *const libc::c_char,
                    buffers.env_ptr() as *const *const libc::c_char,
                );
            }
        } else if let Some(relay) = RelayConfig::from_env() {
            // The takeover transport: an agent's command runs under the relay.
            if let Some(buffers) = unsafe { relay.rewrite(file, argv, envp_ptr, true, spawner(true)) } {
                unsafe { emit_exec_command_start(relay.relay().as_ptr(), buffers.argv_ptr(), buffers.env_ptr()) };
                return libc::execve(
                    relay.relay().as_ptr(),
                    buffers.argv_ptr() as *const *const libc::c_char,
                    buffers.env_ptr() as *const *const libc::c_char,
                );
            }
        }
        // Send CommandStart before exec replaces the process image
        unsafe { emit_exec_command_start(file, argv, envp_ptr) };
        // Note: SIP path rewriting is handled by stackable-hooks propagation layer
        stackable_hooks::call_next!(file, argv)
    }
}

stackable_hooks::hook! {
    unsafe fn execv(file: *const libc::c_char, argv: *const *mut libc::c_char) -> libc::c_int => my_execv {
        // The exec-time veto, before anything else this hook does: a
        // destructive-class command must not be rewritten, reported or
        // executed when the policy refuses it.
        // @spec specs/Agent-Safety-Prompts.md § "Exec-time veto"
        if unsafe { crate::exec_veto::refuse_before_exec(file, argv, crate::exec_veto::Lookup::AsGiven) } {
            return crate::exec_veto::eperm();
        }
        let envp_ptr = environ as *const *mut libc::c_char;
        // Sudo-Broker M7: route an absolute-path/bare elevation binary to the broker.
        if let Some(scfg) = SudoInterceptConfig::from_env() {
            if let Some(buffers) = unsafe { scfg.rewrite(argv, envp_ptr) } {
                return libc::execve(
                    scfg.broker_client.as_ptr(),
                    buffers.argv_ptr() as *const *const libc::c_char,
                    buffers.env_ptr() as *const *const libc::c_char,
                );
            }
        }
        // Check passthrough mode (command recording)
        if let Some(cfg) = PassthroughConfig::from_env() {
            if let Some(buffers) = unsafe { cfg.rewrite(file, argv, envp_ptr) } {
                unsafe { emit_exec_command_start(cfg.ah_path.as_ptr(), buffers.argv_ptr(), buffers.env_ptr()) };
                return libc::execve(
                    cfg.ah_path.as_ptr(),
                    buffers.argv_ptr() as *const *const libc::c_char,
                    buffers.env_ptr() as *const *const libc::c_char,
                );
            }
        } else if let Some(relay) = RelayConfig::from_env() {
            // The takeover transport: an agent's command runs under the relay.
            if let Some(buffers) = unsafe { relay.rewrite(file, argv, envp_ptr, false, spawner(true)) } {
                unsafe { emit_exec_command_start(relay.relay().as_ptr(), buffers.argv_ptr(), buffers.env_ptr()) };
                return libc::execve(
                    relay.relay().as_ptr(),
                    buffers.argv_ptr() as *const *const libc::c_char,
                    buffers.env_ptr() as *const *const libc::c_char,
                );
            }
        }
        // Send CommandStart before exec replaces the process image
        unsafe { emit_exec_command_start(file, argv, envp_ptr) };
        // Note: SIP path rewriting is handled by stackable-hooks propagation layer
        stackable_hooks::call_next!(file, argv)
    }
}

#[cfg(target_os = "linux")]
stackable_hooks::hook! {
    unsafe fn execveat(dirfd: libc::c_int, pathname: *const libc::c_char, argv: *const *mut libc::c_char, envp: *const *mut libc::c_char, flags: libc::c_int) -> libc::c_int => my_execveat {
        // The exec-time veto, before anything else this hook does: a
        // destructive-class command must not be rewritten, reported or
        // executed when the policy refuses it.
        // @spec specs/Agent-Safety-Prompts.md § "Exec-time veto"
        if unsafe { crate::exec_veto::refuse_before_exec(pathname, argv, crate::exec_veto::Lookup::At { dirfd, flags }) } {
            return crate::exec_veto::eperm();
        }
        // Sudo-Broker M7: route an absolute-path/bare elevation binary to the broker.
        if let Some(scfg) = SudoInterceptConfig::from_env() {
            if let Some(buffers) = unsafe { scfg.rewrite(argv, envp) } {
                return stackable_hooks::call_next!(
                    dirfd,
                    scfg.broker_client.as_ptr(),
                    buffers.argv_ptr(),
                    buffers.env_ptr(),
                    flags
                );
            }
        }
        if let Some(cfg) = PassthroughConfig::from_env() {
            if let Some(buffers) = unsafe { cfg.rewrite(pathname, argv, envp) } {
                unsafe { emit_exec_command_start(cfg.ah_path.as_ptr(), buffers.argv_ptr(), buffers.env_ptr()) };
                return stackable_hooks::call_next!(
                    dirfd,
                    cfg.ah_path.as_ptr(),
                    buffers.argv_ptr(),
                    buffers.env_ptr(),
                    flags
                );
            } else if let Some(env_buffers) = unsafe { cfg.env_without_rewrite_skip(envp) } {
                unsafe { emit_exec_command_start(pathname, argv, env_buffers.env_ptr()) };
                return stackable_hooks::call_next!(dirfd, pathname, argv, env_buffers.env_ptr(), flags);
            }
        }
        unsafe { emit_exec_command_start(pathname, argv, envp) };
        stackable_hooks::call_next!(dirfd, pathname, argv, envp, flags)
    }
}

#[cfg(target_os = "linux")]
stackable_hooks::hook! {
    unsafe fn execvpe(file: *const libc::c_char, argv: *const *mut libc::c_char, envp: *const *mut libc::c_char) -> libc::c_int => my_execvpe {
        // The exec-time veto, before anything else this hook does: a
        // destructive-class command must not be rewritten, reported or
        // executed when the policy refuses it.
        // @spec specs/Agent-Safety-Prompts.md § "Exec-time veto"
        if unsafe { crate::exec_veto::refuse_before_exec(file, argv, crate::exec_veto::Lookup::Search { shell_fallback: true }) } {
            return crate::exec_veto::eperm();
        }
        // Sudo-Broker M7: route an absolute-path/bare elevation binary to the broker.
        if let Some(scfg) = SudoInterceptConfig::from_env() {
            if let Some(buffers) = unsafe { scfg.rewrite(argv, envp) } {
                return stackable_hooks::call_next!(
                    scfg.broker_client.as_ptr(),
                    buffers.argv_ptr(),
                    buffers.env_ptr()
                );
            }
        }
        if let Some(cfg) = PassthroughConfig::from_env() {
            if let Some(buffers) = unsafe { cfg.rewrite(file, argv, envp) } {
                unsafe { emit_exec_command_start(cfg.ah_path.as_ptr(), buffers.argv_ptr(), buffers.env_ptr()) };
                return stackable_hooks::call_next!(
                    cfg.ah_path.as_ptr(),
                    buffers.argv_ptr(),
                    buffers.env_ptr()
                );
            } else if let Some(env_buffers) = unsafe { cfg.env_without_rewrite_skip(envp) } {
                unsafe { emit_exec_command_start(file, argv, env_buffers.env_ptr()) };
                return stackable_hooks::call_next!(file, argv, env_buffers.env_ptr());
            }
        } else if let Some(relay) = RelayConfig::from_env() {
            // The takeover transport: an agent's command runs under the relay.
            if let Some(buffers) = unsafe { relay.rewrite(file, argv, envp, true, spawner(true)) } {
                unsafe { emit_exec_command_start(relay.relay().as_ptr(), buffers.argv_ptr(), buffers.env_ptr()) };
                return stackable_hooks::call_next!(
                    relay.relay().as_ptr(),
                    buffers.argv_ptr(),
                    buffers.env_ptr()
                );
            }
        }
        unsafe { emit_exec_command_start(file, argv, envp) };
        stackable_hooks::call_next!(file, argv, envp)
    }
}

stackable_hooks::hook! {
    unsafe fn posix_spawn(pid: *mut libc::pid_t, path: *const libc::c_char, file_actions: *const libc::posix_spawn_file_actions_t, attrp: *const libc::posix_spawnattr_t, argv: *const *mut libc::c_char, envp: *const *mut libc::c_char) -> libc::c_int => my_posix_spawn {
        // The exec-time veto, before anything else this hook does: a
        // destructive-class command must not be rewritten, reported or
        // executed when the policy refuses it.
        // @spec specs/Agent-Safety-Prompts.md § "Exec-time veto"
        if unsafe { crate::exec_veto::refuse_before_spawn(path, argv, file_actions, crate::exec_veto::Lookup::AsGiven) } {
            return libc::EPERM;
        }
        // Sudo-Broker M7: route an absolute-path/bare elevation binary to the broker.
        let sudo_cfg = SudoInterceptConfig::from_env();
        let mut _sudo_buffers: Option<RewriteBuffers> = None;
        // Check passthrough mode (command recording). Parent-side spawn hooks
        // keep the one-shot passthrough marker under remote routing so a
        // long-lived agent's later commands stay rewritten (see
        // `passthrough_config_for_spawn`).
        let rewrite_cfg = passthrough_config_for_spawn();
        let mut _rewrite_buffers: Option<RewriteBuffers> = None;
        let mut _rewrite_env_buffers: Option<EnvBuffers> = None;
        // The takeover transport (when neither rewrite above applies): an
        // agent's command runs under the relay.
        let relay_cfg = if rewrite_cfg.is_none() { RelayConfig::from_env() } else { None };
        let mut _relay_buffers: Option<RewriteBuffers> = None;
        let mut relay_or_original = |p: *const libc::c_char, a: *const *mut libc::c_char, e: *const *mut libc::c_char| {
            if let Some(relay) = relay_cfg.as_ref() {
                if let Some(buffers) = unsafe { relay.rewrite(p, a, e, false, spawner(false)) } {
                    _relay_buffers = Some(buffers);
                    let buf_ref = _relay_buffers.as_ref().unwrap();
                    return (relay.relay().as_ptr(), buf_ref.argv_ptr(), buf_ref.env_ptr());
                }
            }
            (p, a, e)
        };

        // Note: SIP path rewriting is handled by stackable-hooks propagation layer
        let (exec_path, exec_argv, exec_envp) = if let Some(cfg) = sudo_cfg.as_ref() {
            if let Some(buffers) = unsafe { cfg.rewrite(argv, envp) } {
                _sudo_buffers = Some(buffers);
                let buf_ref = _sudo_buffers.as_ref().unwrap();
                (cfg.broker_client.as_ptr(), buf_ref.argv_ptr(), buf_ref.env_ptr())
            } else {
                relay_or_original(path, argv, envp)
            }
        } else if let Some(cfg) = rewrite_cfg.as_ref() {
            if let Some(buffers) = unsafe { cfg.rewrite(path, argv, envp) } {
                _rewrite_buffers = Some(buffers);
                let buf_ref = _rewrite_buffers.as_ref().unwrap();
                (cfg.ah_path.as_ptr(), buf_ref.argv_ptr(), buf_ref.env_ptr())
            } else if let Some(env_buffers) = unsafe { cfg.env_without_rewrite_skip(envp) } {
                _rewrite_env_buffers = Some(env_buffers);
                let buf_ref = _rewrite_env_buffers.as_ref().unwrap();
                (path, argv, buf_ref.env_ptr())
            } else {
                (path, argv, envp)
            }
        } else {
            relay_or_original(path, argv, envp)
        };

        // Call the real posix_spawn first
        let result = stackable_hooks::call_next!(pid, exec_path, file_actions, attrp, exec_argv, exec_envp);

        // If spawn was successful and we have a PID, send CommandStart
        if result == 0 && !pid.is_null() {
// Check if shim is ready (acquire and release lock immediately to avoid deadlock)
            let is_ready = if let Some(mutex) = crate::core::get_or_initialize_shim_state() {
                if let Ok(guard) = mutex.lock() {
                    matches!(*guard, ShimState::Ready { .. })
                } else {
                    false
                }
            } else {
                false
            };

            if is_ready {
                let child_pid = unsafe { *pid } as u32;
                let parent_pid = std::process::id();

                // Get executable path
                let executable = if !exec_path.is_null() {
                    unsafe { CStr::from_ptr(exec_path) }.to_bytes().to_vec()
                } else {
                    b"<null>".to_vec()
                };

                // Get arguments
                let mut args = Vec::new();
                if !exec_argv.is_null() {
                    let mut i = 0;
                    loop {
                        let arg_ptr = unsafe { *exec_argv.offset(i) };
                        if arg_ptr.is_null() {
                            break;
                        }
                        let arg = unsafe { CStr::from_ptr(arg_ptr) }.to_bytes().to_vec();
                        args.push(arg);
                        i += 1;
                    }
                }

                // Get environment
                let mut env = Vec::new();
                if !exec_envp.is_null() {
                    let mut i = 0;
                    loop {
                        let env_ptr = unsafe { *exec_envp.offset(i) };
                        if env_ptr.is_null() {
                            break;
                        }
                        let env_var = unsafe { CStr::from_ptr(env_ptr) }.to_bytes().to_vec();
                        env.push(env_var);
                        i += 1;
                    }
                }

                let cwd = get_current_dir();

                send_command_start(child_pid, parent_pid, &executable, args, env, cwd);

                // Register the child PID for CommandEnd tracking
                register_spawned_child(unsafe { *pid });
            }
        }

        result
    }
}

stackable_hooks::hook! {
    unsafe fn posix_spawnp(pid: *mut libc::pid_t, file: *const libc::c_char, file_actions: *const libc::posix_spawn_file_actions_t, attrp: *const libc::posix_spawnattr_t, argv: *const *mut libc::c_char, envp: *const *mut libc::c_char) -> libc::c_int => my_posix_spawnp {
        // The exec-time veto, before anything else this hook does: a
        // destructive-class command must not be rewritten, reported or
        // executed when the policy refuses it.
        // @spec specs/Agent-Safety-Prompts.md § "Exec-time veto"
        if unsafe { crate::exec_veto::refuse_before_spawn(file, argv, file_actions, crate::exec_veto::Lookup::Search { shell_fallback: false }) } {
            return libc::EPERM;
        }
        // Sudo-Broker M7: route an absolute-path/bare elevation binary to the broker.
        let sudo_cfg = SudoInterceptConfig::from_env();
        let mut _sudo_buffers: Option<RewriteBuffers> = None;
        // Check passthrough mode (command recording). Parent-side spawn hooks
        // keep the one-shot passthrough marker under remote routing so a
        // long-lived agent's later commands stay rewritten (see
        // `passthrough_config_for_spawn`).
        let rewrite_cfg = passthrough_config_for_spawn();
        let mut _rewrite_buffers: Option<RewriteBuffers> = None;
        let mut _rewrite_env_buffers: Option<EnvBuffers> = None;
        // The takeover transport (when neither rewrite above applies): an
        // agent's command runs under the relay.
        let relay_cfg = if rewrite_cfg.is_none() { RelayConfig::from_env() } else { None };
        let mut _relay_buffers: Option<RewriteBuffers> = None;
        let mut relay_or_original = |p: *const libc::c_char, a: *const *mut libc::c_char, e: *const *mut libc::c_char| {
            if let Some(relay) = relay_cfg.as_ref() {
                if let Some(buffers) = unsafe { relay.rewrite(p, a, e, true, spawner(false)) } {
                    _relay_buffers = Some(buffers);
                    let buf_ref = _relay_buffers.as_ref().unwrap();
                    return (relay.relay().as_ptr(), buf_ref.argv_ptr(), buf_ref.env_ptr());
                }
            }
            (p, a, e)
        };

        // Note: SIP path rewriting is handled by stackable-hooks propagation layer
        let (exec_path, exec_argv, exec_envp) = if let Some(cfg) = sudo_cfg.as_ref() {
            if let Some(buffers) = unsafe { cfg.rewrite(argv, envp) } {
                _sudo_buffers = Some(buffers);
                let buf_ref = _sudo_buffers.as_ref().unwrap();
                (cfg.broker_client.as_ptr(), buf_ref.argv_ptr(), buf_ref.env_ptr())
            } else {
                relay_or_original(file, argv, envp)
            }
        } else if let Some(cfg) = rewrite_cfg.as_ref() {
            if let Some(buffers) = unsafe { cfg.rewrite(file, argv, envp) } {
                _rewrite_buffers = Some(buffers);
                let buf_ref = _rewrite_buffers.as_ref().unwrap();
                (cfg.ah_path.as_ptr(), buf_ref.argv_ptr(), buf_ref.env_ptr())
            } else if let Some(env_buffers) = unsafe { cfg.env_without_rewrite_skip(envp) } {
                _rewrite_env_buffers = Some(env_buffers);
                let buf_ref = _rewrite_env_buffers.as_ref().unwrap();
                (file, argv, buf_ref.env_ptr())
            } else {
                (file, argv, envp)
            }
        } else {
            relay_or_original(file, argv, envp)
        };

        // Call the real posix_spawnp first
        let result = stackable_hooks::call_next!(pid, exec_path, file_actions, attrp, exec_argv, exec_envp);

        // If spawn was successful and we have a PID, send CommandStart
        if result == 0 && !pid.is_null() {
// Check if shim is ready (acquire and release lock immediately to avoid deadlock)
            let is_ready = if let Some(mutex) = crate::core::get_or_initialize_shim_state() {
                if let Ok(guard) = mutex.lock() {
                    matches!(*guard, ShimState::Ready { .. })
                } else {
                    false
                }
            } else {
                false
            };

            if is_ready {
                let child_pid = unsafe { *pid } as u32;
                let parent_pid = std::process::id();

                // Get executable path
                let executable = if !exec_path.is_null() {
                    unsafe { CStr::from_ptr(exec_path) }.to_bytes().to_vec()
                } else {
                    b"<null>".to_vec()
                };

                // Get arguments
                let mut args = Vec::new();
                if !exec_argv.is_null() {
                    let mut i = 0;
                    loop {
                        let arg_ptr = unsafe { *exec_argv.offset(i) };
                        if arg_ptr.is_null() {
                            break;
                        }
                        let arg = unsafe { CStr::from_ptr(arg_ptr) }.to_bytes().to_vec();
                        args.push(arg);
                        i += 1;
                    }
                }

                // Get environment
                let mut env = Vec::new();
                if !exec_envp.is_null() {
                    let mut i = 0;
                    loop {
                        let env_ptr = unsafe { *exec_envp.offset(i) };
                        if env_ptr.is_null() {
                            break;
                        }
                        let env_var = unsafe { CStr::from_ptr(env_ptr) }.to_bytes().to_vec();
                        env.push(env_var);
                        i += 1;
                    }
                }

                let cwd = get_current_dir();

                send_command_start(child_pid, parent_pid, &executable, args, env, cwd);

                // Register the child PID for CommandEnd tracking
                register_spawned_child(unsafe { *pid });
            }
        }

        result
    }
}

// FD Lifecycle and I/O Hooks

stackable_hooks::hook! {
    unsafe fn write(fd: libc::c_int, buf: *const c_void, count: libc::size_t) -> libc::ssize_t => my_write {
        let result = stackable_hooks::call_next!(fd, buf, count);

        if result > 0 {
             let slice = std::slice::from_raw_parts(buf as *const u8, result as usize);
             send_command_chunk(fd, slice);
        }

        result
    }
}
stackable_hooks::hook! {
    unsafe fn writev(fd: libc::c_int, iov: *const libc::iovec, iovcnt: libc::c_int) -> libc::ssize_t => my_writev {
        let result = stackable_hooks::call_next!(fd, iov, iovcnt);

        if result > 0 {
             // Reconstruct written data from iov?
             // Or just iterate iov and append until we reach result size?
             let mut remaining = result as usize;
             let mut collected_data = Vec::with_capacity(remaining);

             for i in 0..iovcnt {
                 if remaining == 0 { break; }
                 let iov_ptr = iov.offset(i as isize);
                 let iov_base = (*iov_ptr).iov_base;
                 let iov_len = (*iov_ptr).iov_len;

                 let len = std::cmp::min(iov_len, remaining);
                 let slice = std::slice::from_raw_parts(iov_base as *const u8, len);
                 collected_data.extend_from_slice(slice);
                 remaining -= len;
             }

             send_command_chunk(fd, &collected_data);
        }

        result
    }
}

stackable_hooks::hook! {
    unsafe fn dup(oldfd: libc::c_int) -> libc::c_int => my_dup {
        let newfd = stackable_hooks::call_next!(oldfd);
        if newfd >= 0 {
            update_fd_mapping(oldfd, newfd);
        }
        newfd
    }
}

stackable_hooks::hook! {
    unsafe fn dup2(oldfd: libc::c_int, newfd: libc::c_int) -> libc::c_int => my_dup2 {
        // If newfd was open, it is closed. remove_fd_mapping(newfd) first?
        // dup2 closes newfd silently if open.
        // But we just overwrite mapping, so it is fine.
        let result = stackable_hooks::call_next!(oldfd, newfd);
        if result >= 0 {
            update_fd_mapping(oldfd, newfd);
        }
        result
    }
}

#[cfg(target_os = "linux")]
stackable_hooks::hook! {
    unsafe fn dup3(oldfd: libc::c_int, newfd: libc::c_int, flags: libc::c_int) -> libc::c_int => my_dup3 {
        let result = stackable_hooks::call_next!(oldfd, newfd, flags);
        if result >= 0 {
            update_fd_mapping(oldfd, newfd);
        }
        result
    }
}

stackable_hooks::hook! {
    unsafe fn close(fd: libc::c_int) -> libc::c_int => my_close {
        let result = stackable_hooks::call_next!(fd);
        if result == 0 {
            remove_fd_mapping(fd);
        }
        result
    }
}

#[cfg(target_os = "linux")]
stackable_hooks::hook! {
    unsafe fn fcntl(fd: libc::c_int, cmd: libc::c_int, arg: libc::c_int) -> libc::c_int => my_fcntl {
        let result = stackable_hooks::call_next!(fd, cmd, arg);
        if result >= 0 && (cmd == libc::F_DUPFD || cmd == libc::F_DUPFD_CLOEXEC) {
            update_fd_mapping(fd, result);
        }
        result
    }
}

// sendmsg is often used for socket IO, but can be used for other things.
// For M2 we need to support it.
stackable_hooks::hook! {
    unsafe fn sendmsg(fd: libc::c_int, msg: *const libc::msghdr, flags: libc::c_int) -> libc::ssize_t => my_sendmsg {
        let result = stackable_hooks::call_next!(fd, msg, flags);

        if result > 0 {
             // Extract data from msg.msg_iov
             if !msg.is_null() {
                 let iov = (*msg).msg_iov;
                 let iovcnt = (*msg).msg_iovlen; // size_t or int depending on platform?
                 // libc::msghdr field types vary.
                 // On Linux/macOS msg_iovlen is size_t or int?
                 // In libc crate, it is usually size_t (usize) or int.
                 // I'll cast to isize for offset.

                 let mut remaining = result as usize;
                 let mut collected_data = Vec::with_capacity(remaining);

                 for i in 0..iovcnt {
                     if remaining == 0 { break; }
                     let iov_ptr = iov.add(macos_i32_to_usize!(i));
                     let iov_base = (*iov_ptr).iov_base;
                     let iov_len = (*iov_ptr).iov_len;

                     let len = std::cmp::min(iov_len, remaining);
                     let slice = std::slice::from_raw_parts(iov_base as *const u8, len);
                     collected_data.extend_from_slice(slice);
                     remaining -= len;
                 }
                 send_command_chunk(fd, &collected_data);
             }
        }

        result
    }
}

stackable_hooks::hook! {
    unsafe fn connect(fd: libc::c_int, addr: *const libc::sockaddr, addrlen: libc::socklen_t) -> libc::c_int => my_connect {
        if let Some((redirected, redirected_len)) =
            unsafe { crate::net_redirect::redirected_sockaddr(fd, addr, addrlen) }
        {
            return stackable_hooks::call_next!(
                fd,
                redirected.as_ptr() as *const libc::sockaddr,
                redirected_len
            );
        }

        stackable_hooks::call_next!(fd, addr, addrlen)
    }
}

#[cfg(target_os = "macos")]
stackable_hooks::hook! {
    unsafe fn connectx(
        socket: libc::c_int,
        endpoints: *const libc::sa_endpoints_t,
        associd: libc::sae_associd_t,
        flags: libc::c_uint,
        iov: *const libc::iovec,
        iovcnt: libc::c_uint,
        len: *mut libc::size_t,
        connid: *mut libc::sae_connid_t
    ) -> libc::c_int => my_connectx {
        if !endpoints.is_null() {
            let endpoints_ref = unsafe { &*endpoints };
            if let Some((redirected, redirected_len)) = unsafe {
                crate::net_redirect::redirected_sockaddr(
                    socket,
                    endpoints_ref.sae_dstaddr,
                    endpoints_ref.sae_dstaddrlen,
                )
            } {
                let redirected_endpoints = libc::sa_endpoints_t {
                    sae_srcif: endpoints_ref.sae_srcif,
                    sae_srcaddr: endpoints_ref.sae_srcaddr,
                    sae_srcaddrlen: endpoints_ref.sae_srcaddrlen,
                    sae_dstaddr: redirected.as_ptr() as *const libc::sockaddr,
                    sae_dstaddrlen: redirected_len,
                };

                return stackable_hooks::call_next!(
                    socket,
                    &redirected_endpoints as *const libc::sa_endpoints_t,
                    associd,
                    flags,
                    iov,
                    iovcnt,
                    len,
                    connid
                );
            }
        }

        stackable_hooks::call_next!(
            socket,
            endpoints,
            associd,
            flags,
            iov,
            iovcnt,
            len,
            connid
        )
    }
}

// Process wait hooks for CommandEnd event generation
//
// These hooks intercept wait/waitpid/wait4/waitid to detect when child processes
// exit and send CommandEnd events with exit code and signal information.
//
// Notes:
// - Only processes we explicitly track (via posix_spawn/posix_spawnp) will trigger
//   CommandEnd events to avoid noise from unrelated wait calls
// - WNOHANG option is respected - if the call would not block, we still report if
//   a tracked process exited
// - Stopped/continued processes (WIFSTOPPED, WIFCONTINUED) are not reported

/// Helper function to process wait result and send CommandEnd if appropriate.
///
/// Called from waitpid/wait4 hooks after a successful wait.
fn process_wait_result(pid: libc::pid_t, status: libc::c_int) {
    // Only process actual terminations, not stops/continues
    let is_terminated = libc::WIFEXITED(status) || libc::WIFSIGNALED(status);

    if !is_terminated {
        return;
    }

    // Check if this was a process we tracked
    let start_time = unregister_spawned_child(pid);

    // If we tracked this child, send CommandEnd
    if start_time.is_some() {
        send_command_end(pid, status, start_time);
    }
}

// Wait hooks for CommandEnd tracking.
// Note: These hooks interpose the wait family of syscalls to detect when
// child processes exit and send CommandEnd events. The hooks are defined
// at module scope (not in a submodule) because stackable_hooks::hook!
// generates symbols that must be visible to the dynamic linker.

// Hook for waitpid() - the most commonly used wait function.
// waitpid(pid, status, options) waits for a specific child or any child (pid=-1).
stackable_hooks::hook! {
    unsafe fn waitpid(pid: libc::pid_t, status: *mut libc::c_int, options: libc::c_int) -> libc::pid_t => my_waitpid {
        let result = stackable_hooks::call_next!(pid, status, options);

        // result > 0 means a child process was reaped
        // result == 0 with WNOHANG means no child was ready
        // result == -1 means error
        if result > 0 && !status.is_null() {
            let status_val = unsafe { *status };
            process_wait_result(result, status_val);
        }

        result
    }
}

// Hook for wait() - simple wrapper around waitpid(-1, status, 0).
stackable_hooks::hook! {
    unsafe fn wait(status: *mut libc::c_int) -> libc::pid_t => my_wait {
        let result = stackable_hooks::call_next!(status);

        if result > 0 && !status.is_null() {
            let status_val = unsafe { *status };
            process_wait_result(result, status_val);
        }

        result
    }
}

// Hook for wait4() - BSD-style wait with rusage, commonly used on Linux.
// wait4(pid, status, options, rusage) is similar to waitpid but also fills
// in resource usage information.
#[cfg(target_os = "linux")]
stackable_hooks::hook! {
    unsafe fn wait4(pid: libc::pid_t, status: *mut libc::c_int, options: libc::c_int, rusage: *mut libc::rusage) -> libc::pid_t => my_wait4 {
        let result = stackable_hooks::call_next!(pid, status, options, rusage);

        if result > 0 && !status.is_null() {
            let status_val = unsafe { *status };
            process_wait_result(result, status_val);
        }

        result
    }
}

// Hook for wait4() on macOS.
#[cfg(target_os = "macos")]
stackable_hooks::hook! {
    unsafe fn wait4(pid: libc::pid_t, status: *mut libc::c_int, options: libc::c_int, rusage: *mut libc::rusage) -> libc::pid_t => my_wait4 {
        let result = stackable_hooks::call_next!(pid, status, options, rusage);

        if result > 0 && !status.is_null() {
            let status_val = unsafe { *status };
            process_wait_result(result, status_val);
        }

        result
    }
}

// Hook for waitid() - POSIX extended wait function.
// waitid(idtype, id, infop, options) provides more flexibility than waitpid.
// The result is in the siginfo_t structure rather than a simple status integer.
#[cfg(target_os = "linux")]
stackable_hooks::hook! {
    unsafe fn waitid(idtype: libc::idtype_t, id: libc::id_t, infop: *mut libc::siginfo_t, options: libc::c_int) -> libc::c_int => my_waitid {
        let result = stackable_hooks::call_next!(idtype, id, infop, options);

        // waitid returns 0 on success, -1 on error
        // The actual information is in infop
        if result == 0 && !infop.is_null() {
            let info = unsafe { &*infop };

            // Only process if a child actually terminated
            // CLD_EXITED (1) = child called _exit()
            // CLD_KILLED (2) = child killed by signal
            // CLD_DUMPED (3) = child killed by signal and core dumped
            // CLD_STOPPED (5) = child stopped
            // CLD_CONTINUED (6) = child continued
            let si_code = info.si_code;
            let is_terminated = si_code == libc::CLD_EXITED
                || si_code == libc::CLD_KILLED
                || si_code == libc::CLD_DUMPED;

            if is_terminated {
                let pid = info.si_pid();

                // For waitid, we need to reconstruct a wait status from siginfo_t
                // This is a simplified reconstruction
                let status = if si_code == libc::CLD_EXITED {
                    // Child exited normally - construct WIFEXITED status
                    // Exit status is in si_status, shifted left by 8
                    (info.si_status() << 8) & 0xff00
                } else {
                    // Child killed by signal - construct WIFSIGNALED status
                    // Signal number is in si_status
                    info.si_status() & 0x7f
                };

                let start_time = unregister_spawned_child(pid);
                if start_time.is_some() {
                    send_command_end(pid, status, start_time);
                }
            }
        }

        result
    }
}

// Exit hooks for self-reporting CommandEnd
//
// These hooks intercept exit/_exit/_Exit to send a CommandEnd event for the
// current process before it terminates. This is necessary because:
// 1. The wait hooks only capture when THIS process waits for its children
// 2. When THIS process exits, it's the parent that will call wait
// 3. If the parent doesn't have the shim injected, no CommandEnd would be sent
//
// By hooking exit, we can send CommandEnd for ourselves before termination.

/// Send a CommandEnd event for the current process with the given exit code.
fn send_self_command_end(exit_code: i32) {
    // The end is about this process: `send_command_end` names it by its pid.
    let pid = unsafe { libc::getpid() };

    // Construct a wait-style status value where WIFEXITED is true
    // Status format: (exit_code << 8) | 0 (no signal, normal exit)
    let status = (exit_code << 8) & 0xff00;

    send_command_end(pid, status, None);
}

// Hook for exit() - standard library exit function
// This is the most commonly used exit function in C/C++ programs.
stackable_hooks::hook! {
    unsafe fn exit(status: libc::c_int) -> ! => my_exit {
        // Send CommandEnd for ourselves before exiting
        send_self_command_end(status);

        // Continue with the real exit
        stackable_hooks::call_next!(status)
    }
}

// Hook for _exit() - direct syscall exit (used by _Exit and some low-level code)
// This bypasses atexit handlers and is used by _Exit (C11) and _exit (POSIX).
stackable_hooks::hook! {
    unsafe fn _exit(status: libc::c_int) -> ! => my_underscore_exit {
        // Send CommandEnd for ourselves before exiting
        send_self_command_end(status);

        // Continue with the real _exit
        stackable_hooks::call_next!(status)
    }
}

// ── The directory a spawn changes into (Linux) ────────────────────────────
//
// Recorded against the file-actions object so the veto judges the spawn's
// relative operands where the child will run (`crate::spawn_chdir`,
// specs/Command-Execution-Tracing.md § 8).

#[cfg(target_os = "linux")]
stackable_hooks::hook! {
    unsafe fn posix_spawn_file_actions_addchdir_np(file_actions: *mut libc::posix_spawn_file_actions_t, path: *const libc::c_char) -> libc::c_int => my_posix_spawn_file_actions_addchdir_np {
        let result = stackable_hooks::call_next!(file_actions, path);
        if result == 0 && !path.is_null() {
            // SAFETY: the caller passed a C string, which the real call accepted.
            let bytes = unsafe { std::ffi::CStr::from_ptr(path) }.to_bytes();
            crate::spawn_chdir::record_chdir(file_actions, bytes);
        }
        result
    }
}

#[cfg(target_os = "linux")]
stackable_hooks::hook! {
    unsafe fn posix_spawn_file_actions_addfchdir_np(file_actions: *mut libc::posix_spawn_file_actions_t, fd: libc::c_int) -> libc::c_int => my_posix_spawn_file_actions_addfchdir_np {
        let result = stackable_hooks::call_next!(file_actions, fd);
        if result == 0 {
            crate::spawn_chdir::record_fchdir(file_actions, fd);
        }
        result
    }
}

#[cfg(target_os = "linux")]
stackable_hooks::hook! {
    unsafe fn posix_spawn_file_actions_init(file_actions: *mut libc::posix_spawn_file_actions_t) -> libc::c_int => my_posix_spawn_file_actions_init {
        // Storage reused for a new object starts with no directory change.
        crate::spawn_chdir::forget(file_actions);
        stackable_hooks::call_next!(file_actions)
    }
}

#[cfg(target_os = "linux")]
stackable_hooks::hook! {
    unsafe fn posix_spawn_file_actions_destroy(file_actions: *mut libc::posix_spawn_file_actions_t) -> libc::c_int => my_posix_spawn_file_actions_destroy {
        crate::spawn_chdir::forget(file_actions);
        stackable_hooks::call_next!(file_actions)
    }
}

// The file actions an `addfchdir_np` descriptor may have been given another
// file by, recorded in order with the directory changes above.

#[cfg(target_os = "linux")]
stackable_hooks::hook! {
    unsafe fn posix_spawn_file_actions_addopen(file_actions: *mut libc::posix_spawn_file_actions_t, fd: libc::c_int, path: *const libc::c_char, oflag: libc::c_int, mode: libc::mode_t) -> libc::c_int => my_posix_spawn_file_actions_addopen {
        let result = stackable_hooks::call_next!(file_actions, fd, path, oflag, mode);
        if result == 0 && !path.is_null() {
            // SAFETY: the caller passed a C string, which the real call accepted.
            let bytes = unsafe { std::ffi::CStr::from_ptr(path) }.to_bytes();
            crate::spawn_chdir::record_open(file_actions, fd, bytes);
        }
        result
    }
}

#[cfg(target_os = "linux")]
stackable_hooks::hook! {
    unsafe fn posix_spawn_file_actions_adddup2(file_actions: *mut libc::posix_spawn_file_actions_t, fd: libc::c_int, newfd: libc::c_int) -> libc::c_int => my_posix_spawn_file_actions_adddup2 {
        let result = stackable_hooks::call_next!(file_actions, fd, newfd);
        if result == 0 {
            crate::spawn_chdir::record_dup2(file_actions, fd, newfd);
        }
        result
    }
}

#[cfg(target_os = "linux")]
stackable_hooks::hook! {
    unsafe fn posix_spawn_file_actions_addclose(file_actions: *mut libc::posix_spawn_file_actions_t, fd: libc::c_int) -> libc::c_int => my_posix_spawn_file_actions_addclose {
        let result = stackable_hooks::call_next!(file_actions, fd);
        if result == 0 {
            crate::spawn_chdir::record_close(file_actions, fd);
        }
        result
    }
}

// glibc 2.34: https://man7.org/linux/man-pages/man3/posix_spawn_file_actions_addclosefrom_np.3.html
#[cfg(target_os = "linux")]
stackable_hooks::hook! {
    unsafe fn posix_spawn_file_actions_addclosefrom_np(file_actions: *mut libc::posix_spawn_file_actions_t, from: libc::c_int) -> libc::c_int => my_posix_spawn_file_actions_addclosefrom_np {
        let result = stackable_hooks::call_next!(file_actions, from);
        if result == 0 {
            crate::spawn_chdir::record_close_from(file_actions, from);
        }
        result
    }
}

// ── pidfd_spawn / pidfd_spawnp (Linux, glibc 2.39) ────────────────────────
//
// https://man7.org/linux/man-pages/man3/pidfd_spawn.3.html: glibc runs them
// through its internal `__spawni`, which no `posix_spawn` hook sees, so the
// exec-time veto is applied here; the propagation layer supplies the rebuilt
// environment (Command-Execution-Tracing.md § 8). The started child is not
// reported as a `CommandStart` from here: it is hooked, and reports itself.

#[cfg(target_os = "linux")]
stackable_hooks::hook! {
    unsafe fn pidfd_spawn(pidfd: *mut libc::c_int, path: *const libc::c_char, file_actions: *const libc::posix_spawn_file_actions_t, attrp: *const libc::posix_spawnattr_t, argv: *const *mut libc::c_char, envp: *const *mut libc::c_char) -> libc::c_int => my_pidfd_spawn {
        // @spec specs/Agent-Safety-Prompts.md § "Exec-time veto"
        if unsafe { crate::exec_veto::refuse_before_spawn(path, argv, file_actions, crate::exec_veto::Lookup::AsGiven) } {
            return libc::EPERM;
        }
        stackable_hooks::call_next!(pidfd, path, file_actions, attrp, argv, envp)
    }
}

#[cfg(target_os = "linux")]
stackable_hooks::hook! {
    unsafe fn pidfd_spawnp(pidfd: *mut libc::c_int, file: *const libc::c_char, file_actions: *const libc::posix_spawn_file_actions_t, attrp: *const libc::posix_spawnattr_t, argv: *const *mut libc::c_char, envp: *const *mut libc::c_char) -> libc::c_int => my_pidfd_spawnp {
        // @spec specs/Agent-Safety-Prompts.md § "Exec-time veto"
        if unsafe { crate::exec_veto::refuse_before_spawn(file, argv, file_actions, crate::exec_veto::Lookup::Search { shell_fallback: false }) } {
            return libc::EPERM;
        }
        stackable_hooks::call_next!(pidfd, file, file_actions, attrp, argv, envp)
    }
}
