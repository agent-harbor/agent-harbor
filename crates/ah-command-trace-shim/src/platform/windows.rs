// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Windows implementation using detours via stackable-hooks.
#![allow(non_snake_case)]

use crate::core::{self, SHIM_STATE, ShimState};
use ah_command_trace_client::{ClientConfig, CommandTraceClient};
use ah_command_trace_proto::{CommandChunk, CommandStart};
use ctor::ctor;
use stackable_hooks::{disable_auto_propagation, enable_auto_propagation};
use std::cell::RefCell;
use std::ffi::{CString, c_void};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE};
use windows_sys::Win32::System::Threading::PROCESS_INFORMATION;
use windows_sys::Win32::System::Threading::STARTUPINFOW;

static INITIAL_START_SENT: AtomicBool = AtomicBool::new(false);

thread_local! {
static IN_TRACE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

thread_local! {
    static IN_CREATE_WITH_DLLS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[link(name = "detours", kind = "static")]
unsafe extern "system" {
    fn DetourCreateProcessWithDllsW(
        lpApplicationName: *const u16,
        lpCommandLine: *mut u16,
        lpProcessAttributes: *const windows_sys::Win32::Security::SECURITY_ATTRIBUTES,
        lpThreadAttributes: *const windows_sys::Win32::Security::SECURITY_ATTRIBUTES,
        bInheritHandles: i32,
        dwCreationFlags: u32,
        lpEnvironment: *const c_void,
        lpCurrentDirectory: *const u16,
        lpStartupInfo: *const STARTUPINFOW,
        lpProcessInformation: *mut PROCESS_INFORMATION,
        nDlls: u32,
        rlpDlls: *mut *const i8,
        pfCreateProcessW: *const c_void,
    ) -> i32;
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

thread_local! {
    static CLIENT: RefCell<Option<CommandTraceClient<ah_command_trace_client::io_trait::StandardIO>>> =
        const { RefCell::new(None) };
}

fn debug(msg: &str) {
    let enabled = std::env::var("AH_CMDTRACE_LOG")
        .map(|v| matches!(v.as_str(), "1" | "true" | "TRUE" | "yes" | "YES"))
        .unwrap_or(false);
    if enabled {
        eprintln!("[shim/windows] {msg}");
    }
}

#[ctor]
fn initialize_shim() {
    debug("initialize_shim: begin");
    let state = core::initialize_shim_state();
    let _ = SHIM_STATE.set(std::sync::Mutex::new(state.clone()));

    // Decision-making is shared with Linux and macOS. The Windows-specific
    // connect(2) redirection backend (e.g. via Detours hooks on
    // `WSAConnect`/`connect`) is not yet implemented, so
    // `connect_redirect_hooks` currently lights up only the trace path.
    // When Windows TLS MITM support lands, that backend should observe
    // `decisions.connect_redirect_hooks` and enable its own hooks even
    // when no recorder socket is configured.
    let decisions = core::compute_init_decisions(&state);

    if decisions.auto_propagation {
        debug("initialize_shim: auto_propagation=true");
        enable_auto_propagation();
    } else {
        debug("initialize_shim: auto_propagation=false");
        disable_auto_propagation();
    }

    if decisions.trace_hooks {
        debug("initialize_shim: enabling trace hooks");
        stackable_hooks::enable_hooks();
        debug("initialize_shim: calling initialize_client");
        let _ = initialize_client();
        debug("initialize_shim: initialize_client returned");
    } else if decisions.connect_redirect_hooks {
        // TODO(windows): wire Detours-based connect redirection when the
        // Windows MITM backend lands. For now we keep the propagation path
        // active but do not enable trace hooks, matching the macOS/Linux
        // "connect-only" mode.
        debug("initialize_shim: connect-redirect-only mode (not yet implemented on windows)");
        stackable_hooks::disable_hooks();
    } else {
        debug("initialize_shim: propagation-only mode");
        stackable_hooks::disable_hooks();
    }

    // TODO(windows): mirror the macOS/Linux hide_preload_env logic once the
    // Detours injection harness supports running across a bounded wrapper
    // chain. The Windows agent launch path does not currently rely on this.
    debug("initialize_shim: end");
}

pub fn is_shim_enabled() -> bool {
    matches!(
        crate::core::get_or_initialize_shim_state().and_then(|s| s.lock().ok()),
        Some(ref state) if matches!(**state, ShimState::Ready { .. })
    )
}

pub fn send_keepalive() -> Result<(), Box<dyn std::error::Error>> {
    Ok(())
}

fn initialize_client() -> Result<(), Box<dyn std::error::Error>> {
    debug("initialize_client: begin");
    let _guard = match TraceGuard::try_enter() {
        Some(g) => g,
        None => {
            debug("initialize_client: re-entrant, skipping");
            return Ok(());
        }
    };

    let state_guard = match crate::core::get_or_initialize_shim_state().and_then(|s| s.lock().ok())
    {
        Some(guard) => guard,
        None => return Ok(()),
    };

    let (socket_path, state_clone) = match &*state_guard {
        ShimState::Ready { socket_path, .. } => (socket_path.clone(), state_guard.clone()),
        _ => {
            debug("initialize_client: state not ready");
            return Ok(());
        }
    };
    debug(&format!("initialize_client: socket={socket_path}"));

    drop(state_guard);

    let config = ClientConfig::builder("ah-command-trace-shim", env!("CARGO_PKG_VERSION"))
        .build()
        .map_err(|e| format!("failed to build command-trace client config: {e}"))?;

    let io = ah_command_trace_client::io_trait::StandardIO;
    debug("initialize_client: connecting");
    match CommandTraceClient::connect(std::path::Path::new(&socket_path), &config, io) {
        Ok(client) => {
            debug("initialize_client: connect ok");
            CLIENT.with(|slot| {
                *slot.borrow_mut() = Some(client);
            });
            send_initial_self_start_if_needed();
            core::log_message(&state_clone, "command trace client initialized");
            debug("initialize_client: end ok");
            Ok(())
        }
        Err(e) => {
            debug(&format!("initialize_client: connect failed: {e}"));
            core::log_message(
                &state_clone,
                &format!("command trace client connection failed (will retry): {e}"),
            );
            debug("initialize_client: end err");
            Err(e.into())
        }
    }
}

fn send_command_start(command_start: CommandStart) {
    let _guard = match TraceGuard::try_enter() {
        Some(g) => g,
        None => return,
    };

    let mut sent = CLIENT.with(|slot| {
        if let Some(client) = slot.borrow_mut().as_mut() {
            let _ = client.send_command_start(command_start.clone());
            true
        } else {
            false
        }
    });

    if !sent {
        if initialize_client().is_err() {
            return;
        }
        sent = CLIENT.with(|slot| {
            if let Some(client) = slot.borrow_mut().as_mut() {
                let _ = client.send_command_start(command_start);
                true
            } else {
                false
            }
        });
    }

    let _ = sent;
}

fn send_initial_self_start_if_needed() {
    if INITIAL_START_SENT.swap(true, Ordering::SeqCst) {
        return;
    }

    let pid = std::process::id();
    let executable = std::env::current_exe()
        .ok()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| "<unknown>".to_string())
        .into_bytes();
    let args = std::env::args().skip(1).map(|a| a.into_bytes()).collect::<Vec<Vec<u8>>>();
    let cwd = std::env::current_dir()
        .ok()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| "<unknown>".to_string())
        .into_bytes();

    CLIENT.with(|slot| {
        if let Some(client) = slot.borrow_mut().as_mut() {
            let _ = client.send_command_start(CommandStart {
                command_id: ah_command_trace_proto::command_id_for_pid(pid),
                pid,
                ppid: 0,
                cwd,
                executable,
                args,
                env: Vec::new(),
                start_time_ns: now_ns(),
            });
        }
    });
}

fn send_command_chunk(stream_type: u8, data: &[u8]) {
    let _guard = match TraceGuard::try_enter() {
        Some(g) => g,
        None => return,
    };

    let mut sent = CLIENT.with(|slot| {
        if let Some(client) = slot.borrow_mut().as_mut() {
            let timestamp_ns = SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos() as u64;
            let chunk = CommandChunk {
                command_id: ah_command_trace_proto::command_id_for_pid(std::process::id()),
                stream_type,
                sequence_no: 0,
                data: data.to_vec(),
                pty_offset: None,
                timestamp_ns,
            };
            let _ = client.send_command_chunk(chunk);
            true
        } else {
            false
        }
    });

    if !sent {
        if initialize_client().is_err() {
            return;
        }
        sent = CLIENT.with(|slot| {
            if let Some(client) = slot.borrow_mut().as_mut() {
                let timestamp_ns = SystemTime::now()
                    .duration_since(SystemTime::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos() as u64;
                let chunk = CommandChunk {
                    command_id: ah_command_trace_proto::command_id_for_pid(std::process::id()),
                    stream_type,
                    sequence_no: 0,
                    data: data.to_vec(),
                    pty_offset: None,
                    timestamp_ns,
                };
                let _ = client.send_command_chunk(chunk);
                true
            } else {
                false
            }
        });
    }

    let _ = sent;
}

unsafe fn utf16_ptr_to_string(ptr: *const u16) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    let mut len = 0usize;
    while *ptr.add(len) != 0 {
        len += 1;
    }
    let slice = std::slice::from_raw_parts(ptr, len);
    Some(String::from_utf16_lossy(slice))
}

/// `CREATE_UNICODE_ENVIRONMENT`: `lpEnvironment` is a UTF-16 block
/// (<https://learn.microsoft.com/en-us/windows/win32/procthread/process-creation-flags>).
const CREATE_UNICODE_ENVIRONMENT: u32 = 0x0000_0400;

/// The Agent Harbor launch marker ([`ah_command_trace_proto::AGENT_LAUNCHED_BY_ENV`])
/// in the environment a `CreateProcessW` call gives its child: its
/// `lpEnvironment` block — a sequence of NUL-terminated `NAME=value` strings
/// ended by an empty one, UTF-16 when `CREATE_UNICODE_ENVIRONMENT` is set —
/// or, when that is NULL, this process's own environment, which the child
/// inherits. Only the marker is reported: it is all a consumer of the start
/// reads from the environment on Windows.
unsafe fn launch_marker_env(environment: *const c_void, creation_flags: u32) -> Vec<Vec<u8>> {
    let name = ah_command_trace_proto::AGENT_LAUNCHED_BY_ENV;
    let wanted = |entry: &str| {
        entry
            .split_once('=')
            .is_some_and(|(key, _)| key.eq_ignore_ascii_case(name))
            .then(|| entry.as_bytes().to_vec())
    };
    if environment.is_null() {
        return std::env::var(name)
            .ok()
            .map(|value| vec![format!("{name}={value}").into_bytes()])
            .unwrap_or_default();
    }
    let mut entries = Vec::new();
    if creation_flags & CREATE_UNICODE_ENVIRONMENT != 0 {
        let mut cursor = environment.cast::<u16>();
        loop {
            let mut len = 0usize;
            while *cursor.add(len) != 0 {
                len += 1;
            }
            if len == 0 {
                break;
            }
            let entry = String::from_utf16_lossy(std::slice::from_raw_parts(cursor, len));
            entries.extend(wanted(&entry));
            cursor = cursor.add(len + 1);
        }
    } else {
        let mut cursor = environment.cast::<u8>();
        loop {
            let entry = std::ffi::CStr::from_ptr(cursor.cast());
            let bytes = entry.to_bytes();
            if bytes.is_empty() {
                break;
            }
            cursor = cursor.add(bytes.len() + 1);
            entries.extend(wanted(&String::from_utf8_lossy(bytes)));
        }
    }
    entries
}

fn now_ns() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64
}

#[repr(C)]
struct IoStatusBlock {
    _status_or_pointer: usize,
    information: usize,
}

fn stream_type_for_handle(handle: HANDLE) -> Option<u8> {
    let stdout_handle = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
    let stderr_handle = unsafe { GetStdHandle(STD_ERROR_HANDLE) };
    if handle == stdout_handle {
        Some(0u8)
    } else if handle == stderr_handle {
        Some(1u8)
    } else {
        None
    }
}

stackable_hooks::hook! {
    unsafe fn CreateProcessW(
        lpApplicationName: *const u16,
        lpCommandLine: *mut u16,
        lpProcessAttributes: *const windows_sys::Win32::Security::SECURITY_ATTRIBUTES,
        lpThreadAttributes: *const windows_sys::Win32::Security::SECURITY_ATTRIBUTES,
        bInheritHandles: i32,
        dwCreationFlags: u32,
        lpEnvironment: *const c_void,
        lpCurrentDirectory: *const u16,
        lpStartupInfo: *const windows_sys::Win32::System::Threading::STARTUPINFOW,
        lpProcessInformation: *mut PROCESS_INFORMATION
    ) -> i32 => my_CreateProcessW {
        let result = IN_CREATE_WITH_DLLS.with(|in_progress| {
            if in_progress.get() {
                return stackable_hooks::call_next!(
                    lpApplicationName,
                    lpCommandLine,
                    lpProcessAttributes,
                    lpThreadAttributes,
                    bInheritHandles,
                    dwCreationFlags,
                    lpEnvironment,
                    lpCurrentDirectory,
                    lpStartupInfo,
                    lpProcessInformation
                );
            }

            let dlls = stackable_hooks::libraries_to_inject();
            if dlls.is_empty() {
                return stackable_hooks::call_next!(
                    lpApplicationName,
                    lpCommandLine,
                    lpProcessAttributes,
                    lpThreadAttributes,
                    bInheritHandles,
                    dwCreationFlags,
                    lpEnvironment,
                    lpCurrentDirectory,
                    lpStartupInfo,
                    lpProcessInformation
                );
            }

            let dll_cstrings = dlls
                .into_iter()
                .filter_map(|dll| CString::new(dll).ok())
                .collect::<Vec<CString>>();
            if dll_cstrings.is_empty() {
                return stackable_hooks::call_next!(
                    lpApplicationName,
                    lpCommandLine,
                    lpProcessAttributes,
                    lpThreadAttributes,
                    bInheritHandles,
                    dwCreationFlags,
                    lpEnvironment,
                    lpCurrentDirectory,
                    lpStartupInfo,
                    lpProcessInformation
                );
            }

            let mut dll_ptrs = dll_cstrings.iter().map(|s| s.as_ptr()).collect::<Vec<*const i8>>();
            in_progress.set(true);
            let create_with_dlls = unsafe {
                DetourCreateProcessWithDllsW(
                    lpApplicationName,
                    lpCommandLine,
                    lpProcessAttributes,
                    lpThreadAttributes,
                    bInheritHandles,
                    dwCreationFlags,
                    lpEnvironment,
                    lpCurrentDirectory,
                    lpStartupInfo,
                    lpProcessInformation,
                    dll_ptrs.len() as u32,
                    dll_ptrs.as_mut_ptr(),
                    std::ptr::null(),
                )
            };
            in_progress.set(false);

            if create_with_dlls != 0 {
                return create_with_dlls;
            }

            stackable_hooks::call_next!(
                lpApplicationName,
                lpCommandLine,
                lpProcessAttributes,
                lpThreadAttributes,
                bInheritHandles,
                dwCreationFlags,
                lpEnvironment,
                lpCurrentDirectory,
                lpStartupInfo,
                lpProcessInformation
            )
        });

        if result != 0 && !lpProcessInformation.is_null() {
            let child_pid = (*lpProcessInformation).dwProcessId;
            let parent_pid = std::process::id();
            // The argument vector the child's C runtime builds from the one
            // command-line string (`split_windows_command_line`), argv[0]
            // first, as every other start reports it.
            let argv: Vec<String> = utf16_ptr_to_string(lpCommandLine as *const u16)
                .map(|line| ah_command_trace_proto::split_windows_command_line(&line))
                .unwrap_or_default();
            let executable = utf16_ptr_to_string(lpApplicationName)
                .or_else(|| argv.first().cloned())
                .unwrap_or_else(|| "<unknown>".to_string())
                .into_bytes();
            let args = argv.into_iter().map(String::into_bytes).collect();
            let env = launch_marker_env(lpEnvironment, dwCreationFlags);
            let cwd = utf16_ptr_to_string(lpCurrentDirectory)
                .unwrap_or_else(|| {
                    std::env::current_dir()
                        .ok()
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|| "<unknown>".to_string())
                })
                .into_bytes();
            send_command_start(CommandStart {
                command_id: ah_command_trace_proto::command_id_for_pid(child_pid),
                pid: child_pid,
                ppid: parent_pid,
                cwd,
                executable,
                args,
                env,
                start_time_ns: now_ns(),
            });
        }

        result
    }
}

#[cfg(target_env = "gnu")]
stackable_hooks::hook! {
    unsafe fn write(
        fd: libc::c_int,
        buf: *const c_void,
        count: libc::size_t
    ) -> libc::ssize_t => my_write {
        let result = stackable_hooks::call_next!(fd, buf, count);
        if result > 0 {
            let slice = std::slice::from_raw_parts(buf as *const u8, result as usize);
            if fd == 1 {
                send_command_chunk(0, slice);
            } else if fd == 2 {
                send_command_chunk(1, slice);
            }
        }
        result
    }
}

stackable_hooks::hook! {
    unsafe fn NtWriteFile(
        FileHandle: HANDLE,
        Event: HANDLE,
        ApcRoutine: *const c_void,
        ApcContext: *const c_void,
        IoStatusBlock: *mut IoStatusBlock,
        Buffer: *const c_void,
        Length: u32,
        ByteOffset: *const i64,
        Key: *const u32
    ) -> i32 => my_NtWriteFile {
        let status = stackable_hooks::call_next!(
            FileHandle,
            Event,
            ApcRoutine,
            ApcContext,
            IoStatusBlock,
            Buffer,
            Length,
            ByteOffset,
            Key
        );

        if status >= 0 && !Buffer.is_null() {
            if let Some(stream_type) = stream_type_for_handle(FileHandle) {
                let written = if IoStatusBlock.is_null() {
                    Length as usize
                } else {
                    (*IoStatusBlock).information
                };
                if written > 0 {
                    let slice = std::slice::from_raw_parts(Buffer as *const u8, written);
                    send_command_chunk(stream_type, slice);
                }
            }
        }

        status
    }
}

stackable_hooks::hook! {
    unsafe fn WriteFile(
        hFile: HANDLE,
        lpBuffer: *const c_void,
        nNumberOfBytesToWrite: u32,
        lpNumberOfBytesWritten: *mut u32,
        lpOverlapped: *mut windows_sys::Win32::System::IO::OVERLAPPED
    ) -> i32 => my_WriteFile {
        let result = stackable_hooks::call_next!(
            hFile,
            lpBuffer,
            nNumberOfBytesToWrite,
            lpNumberOfBytesWritten,
            lpOverlapped
        );

        if result != 0 && !lpBuffer.is_null() {
            if let Some(stream_type) = stream_type_for_handle(hFile) {
                let written = if lpNumberOfBytesWritten.is_null() {
                    nNumberOfBytesToWrite as usize
                } else {
                    *lpNumberOfBytesWritten as usize
                };
                if written > 0 {
                    let slice = std::slice::from_raw_parts(lpBuffer as *const u8, written);
                    send_command_chunk(stream_type, slice);
                }
            }
        }

        result
    }
}

stackable_hooks::hook! {
    unsafe fn WriteConsoleA(
        hConsoleOutput: HANDLE,
        lpBuffer: *const c_void,
        nNumberOfCharsToWrite: u32,
        lpNumberOfCharsWritten: *mut u32,
        lpReserved: *const c_void
    ) -> i32 => my_WriteConsoleA {
        let result = stackable_hooks::call_next!(
            hConsoleOutput,
            lpBuffer,
            nNumberOfCharsToWrite,
            lpNumberOfCharsWritten,
            lpReserved
        );

        if result != 0 && !lpBuffer.is_null() {
            if let Some(stream_type) = stream_type_for_handle(hConsoleOutput) {
                let written = if lpNumberOfCharsWritten.is_null() {
                    nNumberOfCharsToWrite as usize
                } else {
                    *lpNumberOfCharsWritten as usize
                };
                if written > 0 {
                    let slice = std::slice::from_raw_parts(lpBuffer as *const u8, written);
                    send_command_chunk(stream_type, slice);
                }
            }
        }

        result
    }
}

stackable_hooks::hook! {
    unsafe fn WriteConsoleW(
        hConsoleOutput: HANDLE,
        lpBuffer: *const u16,
        nNumberOfCharsToWrite: u32,
        lpNumberOfCharsWritten: *mut u32,
        lpReserved: *const c_void
    ) -> i32 => my_WriteConsoleW {
        let result = stackable_hooks::call_next!(
            hConsoleOutput,
            lpBuffer,
            nNumberOfCharsToWrite,
            lpNumberOfCharsWritten,
            lpReserved
        );

        if result != 0 && !lpBuffer.is_null() {
            if let Some(stream_type) = stream_type_for_handle(hConsoleOutput) {
                let written = if lpNumberOfCharsWritten.is_null() {
                    nNumberOfCharsToWrite as usize
                } else {
                    *lpNumberOfCharsWritten as usize
                };
                if written > 0 {
                    let utf16_slice = std::slice::from_raw_parts(lpBuffer, written);
                    let utf8 = String::from_utf16_lossy(utf16_slice).into_bytes();
                    if !utf8.is_empty() {
                        send_command_chunk(stream_type, &utf8);
                    }
                }
            }
        }

        result
    }
}
