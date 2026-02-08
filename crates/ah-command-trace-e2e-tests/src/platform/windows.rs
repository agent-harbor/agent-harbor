// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Windows-specific test utilities for shim injection.

use std::ffi::{CString, c_void};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::ExitStatusExt;
use std::path::Path;
use std::process::Output;
use windows_sys::Win32::Foundation::{HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::Storage::FileSystem::ReadFile;
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, GetExitCodeProcess, INFINITE, PROCESS_INFORMATION, STARTF_USESTDHANDLES,
    STARTUPINFOW, WaitForSingleObject,
};

#[link(name = "detours", kind = "static")]
unsafe extern "system" {
    fn DetourCreateProcessWithDllExW(
        lpApplicationName: *const u16,
        lpCommandLine: *mut u16,
        lpProcessAttributes: *const SECURITY_ATTRIBUTES,
        lpThreadAttributes: *const SECURITY_ATTRIBUTES,
        bInheritHandles: i32,
        dwCreationFlags: u32,
        lpEnvironment: *const c_void,
        lpCurrentDirectory: *const u16,
        lpStartupInfo: *const STARTUPINFOW,
        lpProcessInformation: *mut PROCESS_INFORMATION,
        lpDllName: *const i8,
        pfCreateProcessW: *const c_void,
    ) -> i32;
}

struct EnvGuard {
    key: &'static str,
    old: Option<String>,
}

impl EnvGuard {
    fn set(key: &'static str, value: &str) -> Self {
        let old = std::env::var(key).ok();
        std::env::set_var(key, value);
        Self { key, old }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        if let Some(old) = &self.old {
            std::env::set_var(self.key, old);
        } else {
            std::env::remove_var(self.key);
        }
    }
}

struct HandleGuard(HANDLE);

impl HandleGuard {
    fn new(handle: HANDLE) -> Self {
        Self(handle)
    }

    fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for HandleGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                windows_sys::Win32::Foundation::CloseHandle(self.0);
            }
        }
    }
}

fn quote_windows_arg(arg: &str) -> String {
    if arg.is_empty() {
        return "\"\"".to_string();
    }
    if !arg.contains([' ', '\t', '\n', '\u{0B}', '"']) {
        return arg.to_string();
    }

    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                out.push_str(&"\\".repeat(backslashes * 2 + 1));
                out.push('"');
                backslashes = 0;
            }
            _ => {
                if backslashes > 0 {
                    out.push_str(&"\\".repeat(backslashes));
                    backslashes = 0;
                }
                out.push(ch);
            }
        }
    }
    if backslashes > 0 {
        out.push_str(&"\\".repeat(backslashes * 2));
    }
    out.push('"');
    out
}

fn to_wide_null(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn read_all_pipe(handle: HANDLE) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        let mut read = 0u32;
        let ok = unsafe {
            ReadFile(
                handle,
                buf.as_mut_ptr(),
                buf.len() as u32,
                &mut read,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 || read == 0 {
            break;
        }
        out.extend_from_slice(&buf[..read as usize]);
    }
    Ok(out)
}

/// Inject the shim using Detours and run a command.
pub async fn inject_shim_and_run(
    shim_path: &Path,
    socket_path: &str,
    command: &str,
    args: &[&str],
) -> Result<Output, Box<dyn std::error::Error>> {
    let _enabled = EnvGuard::set("AH_CMDTRACE_ENABLED", "1");
    let _socket = EnvGuard::set("AH_CMDTRACE_SOCKET", socket_path);
    let _log = EnvGuard::set("AH_CMDTRACE_LOG", "1");

    let mut effective_args: Vec<String> = Vec::new();
    let use_cmd_shell = command.eq_ignore_ascii_case("echo");
    let command_for_spawn = if use_cmd_shell {
        effective_args.push("/C".to_string());
        effective_args.push(command.to_string());
        effective_args.extend(args.iter().map(|a| (*a).to_string()));
        "cmd.exe".to_string()
    } else {
        effective_args.extend(args.iter().map(|a| (*a).to_string()));
        command.to_string()
    };

    let mut security = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: std::ptr::null_mut(),
        bInheritHandle: 1,
    };

    let mut stdout_read: HANDLE = std::ptr::null_mut();
    let mut stdout_write: HANDLE = std::ptr::null_mut();
    let mut stderr_read: HANDLE = std::ptr::null_mut();
    let mut stderr_write: HANDLE = std::ptr::null_mut();
    let ok_stdout = unsafe { CreatePipe(&mut stdout_read, &mut stdout_write, &mut security, 0) };
    let ok_stderr = unsafe { CreatePipe(&mut stderr_read, &mut stderr_write, &mut security, 0) };
    if ok_stdout == 0 || ok_stderr == 0 {
        return Err("failed to create child output pipes".into());
    }

    let stdout_read = HandleGuard::new(stdout_read);
    let stdout_write = HandleGuard::new(stdout_write);
    let stderr_read = HandleGuard::new(stderr_read);
    let stderr_write = HandleGuard::new(stderr_write);

    unsafe {
        SetHandleInformation(stdout_read.raw(), HANDLE_FLAG_INHERIT, 0);
        SetHandleInformation(stderr_read.raw(), HANDLE_FLAG_INHERIT, 0);
    }

    let mut startup: STARTUPINFOW = unsafe { std::mem::zeroed() };
    startup.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
    startup.dwFlags = STARTF_USESTDHANDLES;
    startup.hStdInput = unsafe {
        windows_sys::Win32::System::Console::GetStdHandle(
            windows_sys::Win32::System::Console::STD_INPUT_HANDLE,
        )
    };
    startup.hStdOutput = stdout_write.raw();
    startup.hStdError = stderr_write.raw();

    let mut process_info: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };

    let cmdline = std::iter::once(command_for_spawn.as_str())
        .chain(effective_args.iter().map(String::as_str))
        .map(quote_windows_arg)
        .collect::<Vec<_>>()
        .join(" ");

    let application_name_w = to_wide_null(&command_for_spawn);
    let mut command_line_w = to_wide_null(&cmdline);
    let shim_ansi = CString::new(shim_path.to_string_lossy().into_owned())?;

    let created = unsafe {
        DetourCreateProcessWithDllExW(
            application_name_w.as_ptr(),
            command_line_w.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            1,
            CREATE_NO_WINDOW,
            std::ptr::null(),
            std::ptr::null(),
            &startup,
            &mut process_info,
            shim_ansi.as_ptr(),
            std::ptr::null(),
        )
    };
    if created == 0 {
        return Err(format!(
            "DetourCreateProcessWithDllExW failed for command: {}",
            cmdline
        )
        .into());
    }

    let process = HandleGuard::new(process_info.hProcess);
    let thread = HandleGuard::new(process_info.hThread);

    drop(stdout_write);
    drop(stderr_write);

    unsafe {
        WaitForSingleObject(process.raw(), INFINITE);
    }

    let mut exit_code = 1u32;
    unsafe {
        GetExitCodeProcess(process.raw(), &mut exit_code);
    }

    let stdout = read_all_pipe(stdout_read.raw())?;
    let stderr = read_all_pipe(stderr_read.raw())?;

    drop(thread);
    drop(process);

    Ok(Output {
        status: std::process::ExitStatus::from_raw(exit_code),
        stdout,
        stderr,
    })
}
