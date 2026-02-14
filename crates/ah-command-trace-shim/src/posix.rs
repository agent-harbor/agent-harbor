// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared POSIX functionality for command trace interposition

#![allow(clippy::too_many_arguments)] // libc interpose signatures exceed clippy thresholds

use crate::core::{self, ShimState};
#[cfg(target_os = "macos")]
use crate::hook_safe_io::HookSafeIO;
use crate::passthrough::{PassthroughConfig, RewriteBuffers};
use ah_command_trace_client::{ClientConfig, CommandTraceClient};
use ah_command_trace_proto::{CommandChunk, CommandEnd, CommandStart};
use std::collections::HashMap;
use std::ffi::{CStr, OsString, c_void};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::Path;
use std::sync::Mutex;
use std::time::SystemTime;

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
}

struct TraceGuard;

impl TraceGuard {
    fn try_enter() -> Option<Self> {
        if IN_TRACE.with(|c| c.get()) {
            None
        } else {
            IN_TRACE.with(|c| c.set(true));
            Some(Self)
        }
    }
}

impl Drop for TraceGuard {
    fn drop(&mut self) {
        IN_TRACE.with(|c| c.set(false));
    }
}

/// Global client connection to the command trace server
#[cfg(target_os = "macos")]
static CLIENT: Mutex<Option<CommandTraceClient<HookSafeIO>>> = Mutex::new(None);

#[cfg(not(target_os = "macos"))]
static CLIENT: Mutex<Option<CommandTraceClient<ah_command_trace_client::io_trait::StandardIO>>> =
    Mutex::new(None);

/// Tracks spawned child processes for CommandEnd event correlation.
///
/// Maps child PID to the timestamp (in nanoseconds since Unix epoch) when
/// the process was spawned. This is used to calculate duration when the
/// process exits.
static SPAWNED_CHILDREN: Mutex<Option<HashMap<libc::pid_t, u64>>> = Mutex::new(None);

/// Register a spawned child process for later CommandEnd tracking.
///
/// Called from posix_spawn/posix_spawnp hooks after a successful spawn.
fn register_spawned_child(pid: libc::pid_t) {
    let start_time_ns = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64;

    if let Ok(mut guard) = SPAWNED_CHILDREN.lock() {
        let map = guard.get_or_insert_with(HashMap::new);
        map.insert(pid, start_time_ns);
    }
}

/// Unregister a spawned child and return its start time if it was tracked.
///
/// Called from wait/waitpid hooks when a child process exits.
fn unregister_spawned_child(pid: libc::pid_t) -> Option<u64> {
    if let Ok(mut guard) = SPAWNED_CHILDREN.lock() {
        if let Some(map) = guard.as_mut() {
            return map.remove(&pid);
        }
    }
    None
}

/// Initialize the client connection to the command trace server
pub fn initialize_client() -> Result<(), Box<dyn std::error::Error>> {
    // Prevent recursion during initialization
    let _guard = match TraceGuard::try_enter() {
        Some(g) => g,
        None => return Ok(()),
    };

    let state_guard = match crate::core::get_or_initialize_shim_state().and_then(|s| s.lock().ok())
    {
        Some(guard) => guard,
        None => return Ok(()),
    };

    let (socket_path, state_clone) = match &*state_guard {
        ShimState::Ready { socket_path, .. } => (socket_path.clone(), state_guard.clone()),
        _ => return Ok(()),
    };

    drop(state_guard);

    let config = ClientConfig::builder("ah-command-trace-shim", env!("CARGO_PKG_VERSION"))
        .build()
        .map_err(|e| format!("Failed to build client config: {}", e))?;

    #[cfg(target_os = "macos")]
    let io = HookSafeIO;
    #[cfg(not(target_os = "macos"))]
    let io = ah_command_trace_client::io_trait::StandardIO;

    match CommandTraceClient::connect(Path::new(&socket_path), &config, io) {
        Ok(mut client) => {
            // Self-report this process so exec-based launches are captured.
            let self_start = build_self_command_start();
            if let Err(e) = client.send_command_start(self_start) {
                core::log_message(
                    &state_clone,
                    &format!("Failed to self-report CommandStart: {}", e),
                );
            }

            *CLIENT.lock().unwrap() = Some(client);
            core::log_message(
                &state_clone,
                "Command trace client initialized (self-reported)",
            );
            Ok(())
        }
        Err(e) => {
            core::log_message(
                &state_clone,
                &format!("Connection attempt failed (will retry): {}", e),
            );
            // Don't set state to Error - just return error and let caller retry
            Err(e.into())
        }
    }
}

/// Send a CommandStart message, establishing connection if needed
pub fn send_command_start(
    pid: u32,
    ppid: u32,
    executable: &[u8],
    args: Vec<Vec<u8>>,
    env: Vec<Vec<u8>>,
    cwd: Vec<u8>,
) {
    // Prevent recursion/deadlock (e.g. if we hold CLIENT lock and write triggers hook)
    let _guard = match TraceGuard::try_enter() {
        Some(g) => g,
        None => {
            return;
        }
    };

    // Check if shim is still ready before attempting connection
    if let Some(ref state_guard) =
        crate::core::get_or_initialize_shim_state().and_then(|s| s.lock().ok())
    {
        if !matches!(**state_guard, crate::core::ShimState::Ready { .. }) {
            // Shim is disabled or in error state, don't attempt connection
            return;
        }
    } else {
        // Can't access shim state, don't attempt connection
        return;
    }

    // Try to get or establish a client connection
    let mut client_guard = CLIENT.lock().unwrap();
    if client_guard.is_none() {
        drop(client_guard); // Release the lock before calling initialize_client

        // Drop guard temporarily to allow initialize_client to re-enter (it has its own guard check)
        drop(_guard);

        if initialize_client().is_err() {
            return;
        }

        // Re-acquire guard for the rest of this function
        let _guard = match TraceGuard::try_enter() {
            Some(g) => g,
            None => return,
        };

        client_guard = CLIENT.lock().unwrap();
        if client_guard.is_none() {
            return;
        }
    }

    if let Some(ref mut client) = *client_guard {
        let start_time_ns = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u64;

        let command_start = CommandStart {
            command_id: 0, // Will be assigned by server
            pid,
            ppid,
            cwd,
            executable: executable.to_vec(),
            args,
            env,
            start_time_ns,
        };

        let _ = client.send_command_start(command_start);
    }
}

/// Send a CommandChunk message
pub fn send_command_chunk(fd: i32, data: &[u8]) {
    // Prevent recursion (e.g. if client logs to stderr or writes to traced FD)
    let _guard = match TraceGuard::try_enter() {
        Some(g) => g,
        None => return,
    };

    let stream_type = if let Some(ref state_guard) =
        crate::core::get_or_initialize_shim_state().and_then(|s| s.lock().ok())
    {
        if let ShimState::Ready { fd_table, .. } = &**state_guard {
            fd_table.get(&fd).copied()
        } else {
            None
        }
    } else {
        None
    };

    if let Some(stream_type) = stream_type {
        let mut client_guard = CLIENT.lock().unwrap();
        // Ensure connected
        if client_guard.is_none() {
            drop(client_guard);

            // Drop guard to allow initialize_client to run
            drop(_guard);

            if initialize_client().is_err() {
                let msg = b"[ah-command-trace-shim] Unable to establish client connection\n";
                unsafe {
                    libc::write(2, msg.as_ptr() as *const libc::c_void, msg.len());
                }
                return;
            }

            // Re-acquire guard
            let _guard = match TraceGuard::try_enter() {
                Some(g) => g,
                None => return,
            };

            client_guard = CLIENT.lock().unwrap();
            if client_guard.is_none() {
                let msg = b"[ah-command-trace-shim] Client connection unavailable\n";
                unsafe {
                    libc::write(2, msg.as_ptr() as *const libc::c_void, msg.len());
                }
                return;
            }
        }

        if let Some(ref mut client) = *client_guard {
            let timestamp_ns = SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos() as u64;

            let chunk = CommandChunk {
                command_id: 0, // Server resolves this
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
                unsafe {
                    libc::write(2, msg.as_ptr() as *const libc::c_void, msg.len());
                }
            }
        }
    }
}

/// Send a CommandEnd message for a terminated child process.
///
/// This is called from wait/waitpid/wait4 hooks when a child process exits.
/// The function extracts exit code and signal information from the wait status
/// and sends a CommandEnd event to the server.
///
/// # Arguments
///
/// * `pid` - The PID of the terminated child process
/// * `status` - The wait status as returned by wait/waitpid (WIFEXITED, WIFSIGNALED, etc.)
/// * `start_time_ns` - Optional start time from our tracking; if None, we use current time
pub fn send_command_end(pid: libc::pid_t, status: libc::c_int, _start_time_ns: Option<u64>) {
    // Prevent recursion/deadlock
    let _guard = match TraceGuard::try_enter() {
        Some(g) => g,
        None => return,
    };

    // Check if shim is ready
    if let Some(ref state_guard) =
        crate::core::get_or_initialize_shim_state().and_then(|s| s.lock().ok())
    {
        if !matches!(**state_guard, crate::core::ShimState::Ready { .. }) {
            return;
        }
    } else {
        return;
    }

    // Try to get or establish a client connection
    let mut client_guard = CLIENT.lock().unwrap();
    if client_guard.is_none() {
        drop(client_guard);
        drop(_guard);

        if initialize_client().is_err() {
            return;
        }

        let _guard = match TraceGuard::try_enter() {
            Some(g) => g,
            None => return,
        };

        client_guard = CLIENT.lock().unwrap();
        if client_guard.is_none() {
            return;
        }
    }

    if let Some(ref mut client) = *client_guard {
        let end_time_ns = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u64;

        // Extract exit code and signal from wait status using libc macros
        // WIFEXITED: true if child terminated normally (via exit() or _exit())
        // WEXITSTATUS: exit code if WIFEXITED is true
        // WIFSIGNALED: true if child was terminated by a signal
        // WTERMSIG: signal number if WIFSIGNALED is true
        // Extract exit code and signal from wait status using libc macros
        let (exit_code, signal) = if libc::WIFEXITED(status) {
            (libc::WEXITSTATUS(status) as u32, 0u32)
        } else if libc::WIFSIGNALED(status) {
            (0u32, libc::WTERMSIG(status) as u32)
        } else {
            // Process was stopped or continued (WIFSTOPPED, WIFCONTINUED)
            // We don't send CommandEnd for these cases
            return;
        };

        let command_end = CommandEnd {
            command_id: 0, // Server resolves this based on PID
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
    }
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
        command_id: 0,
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
        let pid = stackable_hooks::call_next!();

        // In the child process, re-establish a fresh client connection so
        // stdout/stderr from forked-but-not-exec'd children are still forwarded.
        if pid == 0 {
            // Reset any inherited client handle (sockets are not fork-safe).
            if let Ok(mut guard) = CLIENT.lock() {
                *guard = None;
            }

            // Only attempt to reconnect when the shim is ready; fail open otherwise.
            if let Some(state_mutex) = crate::core::get_or_initialize_shim_state() {
                if let Ok(state) = state_mutex.lock() {
                    if matches!(*state, ShimState::Ready { .. }) {
                        drop(state);
                        let _ = initialize_client();
                    }
                }
            }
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

stackable_hooks::hook! {
    unsafe fn execve(path: *const libc::c_char, argv: *const *mut libc::c_char, envp: *const *mut libc::c_char) -> libc::c_int => my_execve {
        // Check passthrough mode (command recording)
        if let Some(cfg) = PassthroughConfig::from_env() {
            if let Some(buffers) = unsafe { cfg.rewrite(argv, envp) } {
                // Send CommandStart before exec replaces the process image
                unsafe { emit_exec_command_start(cfg.ah_path.as_ptr(), buffers.argv_ptr(), buffers.env_ptr()) };
                return stackable_hooks::call_next!(
                    cfg.ah_path.as_ptr(),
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
        let envp_ptr = environ as *const *mut libc::c_char;
        // Check passthrough mode (command recording)
        if let Some(cfg) = PassthroughConfig::from_env() {
            if let Some(buffers) = unsafe { cfg.rewrite(argv, envp_ptr) } {
                unsafe { emit_exec_command_start(cfg.ah_path.as_ptr(), buffers.argv_ptr(), buffers.env_ptr()) };
                return libc::execve(
                    cfg.ah_path.as_ptr(),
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
        let envp_ptr = environ as *const *mut libc::c_char;
        // Check passthrough mode (command recording)
        if let Some(cfg) = PassthroughConfig::from_env() {
            if let Some(buffers) = unsafe { cfg.rewrite(argv, envp_ptr) } {
                unsafe { emit_exec_command_start(cfg.ah_path.as_ptr(), buffers.argv_ptr(), buffers.env_ptr()) };
                return libc::execve(
                    cfg.ah_path.as_ptr(),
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
        if let Some(cfg) = PassthroughConfig::from_env() {
            if let Some(buffers) = unsafe { cfg.rewrite(argv, envp) } {
                unsafe { emit_exec_command_start(cfg.ah_path.as_ptr(), buffers.argv_ptr(), buffers.env_ptr()) };
                return stackable_hooks::call_next!(
                    dirfd,
                    cfg.ah_path.as_ptr(),
                    buffers.argv_ptr(),
                    buffers.env_ptr(),
                    flags
                );
            }
        }
        unsafe { emit_exec_command_start(pathname, argv, envp) };
        stackable_hooks::call_next!(dirfd, pathname, argv, envp, flags)
    }
}

#[cfg(target_os = "linux")]
stackable_hooks::hook! {
    unsafe fn execvpe(file: *const libc::c_char, argv: *const *mut libc::c_char, envp: *const *mut libc::c_char) -> libc::c_int => my_execvpe {
        if let Some(cfg) = PassthroughConfig::from_env() {
            if let Some(buffers) = unsafe { cfg.rewrite(argv, envp) } {
                unsafe { emit_exec_command_start(cfg.ah_path.as_ptr(), buffers.argv_ptr(), buffers.env_ptr()) };
                return stackable_hooks::call_next!(
                    cfg.ah_path.as_ptr(),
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
        // Check passthrough mode (command recording)
        let rewrite_cfg = PassthroughConfig::from_env();
        let mut _rewrite_buffers: Option<RewriteBuffers> = None;

        // Note: SIP path rewriting is handled by stackable-hooks propagation layer
        let (exec_path, exec_argv, exec_envp) = if let Some(cfg) = rewrite_cfg.as_ref() {
            if let Some(buffers) = unsafe { cfg.rewrite(argv, envp) } {
                _rewrite_buffers = Some(buffers);
                let buf_ref = _rewrite_buffers.as_ref().unwrap();
                (cfg.ah_path.as_ptr(), buf_ref.argv_ptr(), buf_ref.env_ptr())
            } else {
                (path, argv, envp)
            }
        } else {
            (path, argv, envp)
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
        // Check passthrough mode (command recording)
        let rewrite_cfg = PassthroughConfig::from_env();
        let mut _rewrite_buffers: Option<RewriteBuffers> = None;

        // Note: SIP path rewriting is handled by stackable-hooks propagation layer
        let (exec_path, exec_argv, exec_envp) = if let Some(cfg) = rewrite_cfg.as_ref() {
            if let Some(buffers) = unsafe { cfg.rewrite(argv, envp) } {
                _rewrite_buffers = Some(buffers);
                let buf_ref = _rewrite_buffers.as_ref().unwrap();
                (cfg.ah_path.as_ptr(), buf_ref.argv_ptr(), buf_ref.env_ptr())
            } else {
                (file, argv, envp)
            }
        } else {
            (file, argv, envp)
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
    // Use the current PID as the command_id (will be resolved by the server)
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
