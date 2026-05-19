// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! End-to-end smoke tests for the Windows sandbox.
//!
//! This crate provides test utilities for exercising the full Windows sandbox
//! stack: Job Objects, drive substitution, and DLL injection with API hooks.

#![deny(clippy::unwrap_used, clippy::expect_used)]

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Once;

/// Build the sandbox interpose shim DLL if it hasn't been built already.
fn ensure_shim_built() {
    static BUILD_ONCE: Once = Once::new();
    BUILD_ONCE.call_once(|| {
        let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
        let status = Command::new(cargo)
            .args(["build", "-p", "ah-sandbox-interpose-shim"])
            .status()
            .unwrap_or_else(|e| {
                panic!("failed to invoke cargo build for ah-sandbox-interpose-shim: {e}")
            });
        if !status.success() {
            panic!("failed to build ah-sandbox-interpose-shim");
        }
    });
}

/// Build the sandbox test helper binary if it hasn't been built already.
fn ensure_helper_built() {
    static BUILD_ONCE: Once = Once::new();
    BUILD_ONCE.call_once(|| {
        let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
        let status = Command::new(cargo)
            .args([
                "build",
                "-p",
                "ah-sandbox-windows-e2e-tests",
                "--bin",
                "sandbox_test_helper",
            ])
            .status()
            .unwrap_or_else(|e| {
                panic!("failed to invoke cargo build for sandbox_test_helper: {e}")
            });
        if !status.success() {
            panic!("failed to build sandbox_test_helper");
        }
    });
}

fn target_search_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();

    if let Ok(target_dir) = std::env::var("CARGO_TARGET_DIR") {
        roots.push(PathBuf::from(target_dir));
    }

    roots.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("..").join("target"));

    roots.sort();
    roots.dedup();
    roots
}

fn find_dll_in_root(root: &Path, profile: &str) -> Option<PathBuf> {
    let deps_dir = root.join(profile).join("deps");
    if !deps_dir.exists() {
        return None;
    }

    let read_dir = std::fs::read_dir(&deps_dir).ok()?;

    let mut candidates: Vec<PathBuf> = read_dir
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(OsStr::to_str)
                .map(|name| name.starts_with("ah_sandbox_interpose_shim") && name.ends_with(".dll"))
                .unwrap_or(false)
        })
        .collect();

    candidates.sort();
    candidates.into_iter().find(|p| p.is_file())
}

fn locate_shim_dll(profile: &str) -> PathBuf {
    // The shim DLL is expected to be present, built either by
    // `build-rust-test-binaries` (the standard `just test-rust` workflow)
    // or by an explicit `cargo build -p ah-sandbox-interpose-shim`. We
    // intentionally do NOT invoke cargo here unconditionally because
    // nextest fan-out makes ~100 parallel test processes pile up on the
    // workspace lock — each invocation that should be a 200 ms no-op
    // serialises into the next, multiplying per-test latency by ~50× even
    // though no actual build work is needed. (This crate measured 53 s on
    // every test when ensure_shim_built() was hit eagerly from every
    // process.) `ensure_shim_built()` is still called as a fallback when
    // the DLL is genuinely missing on disk; that one-time build happens at
    // most once per parallel batch because of the `Once` guard inside.
    let roots = target_search_roots();

    for root in &roots {
        if let Some(path) = find_dll_in_root(root, profile) {
            return path;
        }
    }

    // Fallback: DLL not present on any root. Build it once, then re-scan.
    ensure_shim_built();

    for root in &roots {
        if let Some(path) = find_dll_in_root(root, profile) {
            return path;
        }
    }

    panic!(
        "unable to locate ah_sandbox_interpose_shim.dll for profile '{}' in target roots {:?}",
        profile, roots
    );
}

/// Find the path to the built interpose shim DLL.
pub fn find_shim_dll_path() -> PathBuf {
    let profile = std::env::var("PROFILE").unwrap_or_else(|_| "debug".into());
    locate_shim_dll(&profile)
}

fn find_binary_in_root(root: &Path, profile: &str, name: &str) -> Option<PathBuf> {
    let bin_path = root.join(profile).join(format!("{name}.exe"));
    if bin_path.is_file() {
        return Some(bin_path);
    }
    // Also try without .exe for cross-compilation checks
    let bin_path_no_ext = root.join(profile).join(name);
    if bin_path_no_ext.is_file() {
        return Some(bin_path_no_ext);
    }
    None
}

fn locate_helper_binary(profile: &str) -> PathBuf {
    // Same rationale as `locate_shim_dll`: avoid invoking cargo from every
    // parallel test process. The helper binary is built by
    // `build-rust-test-binaries`; only fall back to a build invocation when
    // the artifact is genuinely missing.
    let roots = target_search_roots();

    for root in &roots {
        if let Some(path) = find_binary_in_root(root, profile, "sandbox_test_helper") {
            return path;
        }
    }

    ensure_helper_built();

    for root in &roots {
        if let Some(path) = find_binary_in_root(root, profile, "sandbox_test_helper") {
            return path;
        }
    }

    panic!(
        "unable to locate sandbox_test_helper binary for profile '{}' in target roots {:?}",
        profile, roots
    );
}

/// Find the path to the built sandbox test helper binary.
pub fn find_helper_path() -> PathBuf {
    let profile = std::env::var("PROFILE").unwrap_or_else(|_| "debug".into());
    locate_helper_binary(&profile)
}

/// Create a temporary overlay directory structure that simulates what the
/// sandbox expects. The structure places files under `<tempdir>/C/...` etc.
/// so that when a drive substitution maps a drive letter to the tempdir,
/// file path rewrites like `C:\testfile.txt` -> `<drive>:\C\testfile.txt`
/// will resolve correctly.
///
/// Returns the temporary directory (caller must keep it alive).
pub fn create_overlay_dir() -> tempfile::TempDir {
    let dir = tempfile::TempDir::new()
        .unwrap_or_else(|e| panic!("failed to create temporary overlay directory: {e}"));
    // Create subdirectories for common drive letters
    std::fs::create_dir_all(dir.path().join("C"))
        .unwrap_or_else(|e| panic!("failed to create C overlay dir: {e}"));
    std::fs::create_dir_all(dir.path().join("D"))
        .unwrap_or_else(|e| panic!("failed to create D overlay dir: {e}"));
    dir
}

/// Create a test file in the overlay directory under the given drive letter subdir.
///
/// For example, `place_overlay_file(&dir, "C", "testfile.txt", b"hello")`
/// creates `<dir>/C/testfile.txt` with content `hello`.
pub fn place_overlay_file(
    overlay_dir: &Path,
    drive_letter: &str,
    relative_path: &str,
    content: &[u8],
) {
    let file_path = overlay_dir.join(drive_letter).join(relative_path);
    if let Some(parent) = file_path.parent() {
        std::fs::create_dir_all(parent)
            .unwrap_or_else(|e| panic!("failed to create parent dirs in overlay: {e}"));
    }
    std::fs::write(&file_path, content)
        .unwrap_or_else(|e| panic!("failed to write overlay test file: {e}"));
}

// Re-export for use in tests
#[cfg(windows)]
pub use ah_sandbox_windows::appcontainer;
pub use ah_sandbox_windows::cache_paths;
#[cfg(windows)]
pub use ah_sandbox_windows::conpty;
#[cfg(windows)]
pub use ah_sandbox_windows::drive_subst;
#[cfg(windows)]
pub use ah_sandbox_windows::job_object;
#[cfg(windows)]
pub use ah_sandbox_windows::launcher;
#[cfg(windows)]
pub use ah_sandbox_windows::orphan_cleanup;
pub use ah_sandbox_windows::path_classifier;
pub use ah_sandbox_windows::policy;
#[cfg(windows)]
pub use ah_sandbox_windows::process_security;
#[cfg(windows)]
pub use ah_sandbox_windows::session_registry;
#[cfg(windows)]
pub use ah_sandbox_windows::supervisor;
#[cfg(windows)]
pub use ah_sandbox_windows::token;
pub use ah_sandbox_windows::virtualization;

/// Windows-specific test helpers for launching processes with DLL injection.
#[cfg(windows)]
pub mod inject {
    use std::ffi::{CString, c_void};
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use std::process::Output;

    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation,
        WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    use windows_sys::Win32::Storage::FileSystem::ReadFile;
    use windows_sys::Win32::System::Pipes::CreatePipe;
    use windows_sys::Win32::System::Threading::{
        CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, GetExitCodeProcess,
        PROCESS_INFORMATION, ResumeThread, STARTF_USESTDHANDLES, STARTUPINFOW, TerminateProcess,
        WaitForSingleObject,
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

    /// RAII guard for Windows HANDLE values. Closes the handle on drop.
    pub struct HandleGuard(HANDLE);

    impl HandleGuard {
        /// Wrap a raw HANDLE.
        pub fn new(handle: HANDLE) -> Self {
            Self(handle)
        }

        /// Get the raw HANDLE value.
        pub fn raw(&self) -> HANDLE {
            self.0
        }
    }

    impl Drop for HandleGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    fn to_wide_null(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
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

    /// Build a Unicode environment block from key-value pairs.
    /// Each entry is `KEY=VALUE\0`, terminated by an extra `\0`.
    fn build_unicode_env_block(vars: &[(String, String)]) -> Vec<u16> {
        let mut all_vars: Vec<(String, String)> = std::env::vars().collect();

        // Add/override with extra vars
        for (key, value) in vars {
            all_vars.retain(|(k, _)| !k.eq_ignore_ascii_case(key));
            all_vars.push((key.clone(), value.clone()));
        }

        // Sort by key (Windows convention)
        all_vars.sort_by(|(a, _), (b, _)| a.to_ascii_uppercase().cmp(&b.to_ascii_uppercase()));

        let mut block = Vec::new();
        for (key, value) in &all_vars {
            let entry = format!("{key}={value}");
            block.extend(entry.encode_utf16());
            block.push(0);
        }
        block.push(0); // double-null terminator
        block
    }

    /// Launch a process with the interpose DLL injected via Detours.
    ///
    /// Captures stdout and stderr, waits up to `timeout_ms` for the process to
    /// complete. If the process is optionally assigned to a Job Object.
    ///
    /// Returns the process output.
    pub fn launch_with_dll(
        helper_path: &Path,
        args: &[&str],
        dll_path: &Path,
        env_vars: &[(String, String)],
        job_handle: Option<HANDLE>,
        timeout_ms: u32,
    ) -> Result<Output, String> {
        let mut security = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: std::ptr::null_mut(),
            bInheritHandle: 1,
        };

        let mut stdout_read: HANDLE = std::ptr::null_mut();
        let mut stdout_write: HANDLE = std::ptr::null_mut();
        let mut stderr_read: HANDLE = std::ptr::null_mut();
        let mut stderr_write: HANDLE = std::ptr::null_mut();

        let ok_stdout =
            unsafe { CreatePipe(&mut stdout_read, &mut stdout_write, &mut security, 0) };
        let ok_stderr =
            unsafe { CreatePipe(&mut stderr_read, &mut stderr_write, &mut security, 0) };
        if ok_stdout == 0 || ok_stderr == 0 {
            return Err("failed to create child output pipes".to_string());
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

        // Build command line: "helper_path" arg1 arg2 ...
        let helper_str = helper_path.to_string_lossy();
        let mut cmdline = format!("\"{}\"", helper_str);
        for arg in args {
            cmdline.push(' ');
            if arg.contains(' ') || arg.contains('"') {
                cmdline.push('"');
                cmdline.push_str(arg);
                cmdline.push('"');
            } else {
                cmdline.push_str(arg);
            }
        }

        let mut command_line_w = to_wide_null(&cmdline);
        let dll_ansi = CString::new(dll_path.to_string_lossy().into_owned())
            .map_err(|e| format!("invalid DLL path: {e}"))?;

        // Build environment block
        let env_block = build_unicode_env_block(env_vars);

        // Determine creation flags
        let mut creation_flags = CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT;
        if job_handle.is_some() {
            creation_flags |= CREATE_SUSPENDED;
        }

        let created = unsafe {
            DetourCreateProcessWithDllExW(
                std::ptr::null(),
                command_line_w.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                1,
                creation_flags,
                env_block.as_ptr() as *const c_void,
                std::ptr::null(),
                &startup,
                &mut process_info,
                dll_ansi.as_ptr(),
                std::ptr::null(),
            )
        };

        if created == 0 {
            let win_err = unsafe { GetLastError() };
            return Err(format!(
                "DetourCreateProcessWithDllExW failed (GetLastError={})",
                win_err
            ));
        }

        let process = HandleGuard::new(process_info.hProcess);
        let thread = HandleGuard::new(process_info.hThread);

        // Assign to job object if provided
        if let Some(job) = job_handle {
            let assign_result = unsafe {
                windows_sys::Win32::System::JobObjects::AssignProcessToJobObject(job, process.raw())
            };
            if assign_result == 0 {
                let win_err = unsafe { GetLastError() };
                unsafe {
                    TerminateProcess(process.raw(), 1);
                }
                return Err(format!(
                    "AssignProcessToJobObject failed (GetLastError={})",
                    win_err
                ));
            }

            // Resume the suspended process
            let resume_result = unsafe { ResumeThread(thread.raw()) };
            if resume_result == u32::MAX {
                let win_err = unsafe { GetLastError() };
                return Err(format!("ResumeThread failed (GetLastError={})", win_err));
            }
        }

        // Close write ends of pipes so reads will EOF when child exits
        drop(stdout_write);
        drop(stderr_write);

        // Read stdout and stderr in separate threads
        let stdout_read_handle = stdout_read.raw() as usize;
        let stderr_read_handle = stderr_read.raw() as usize;
        let stdout_reader = std::thread::spawn(move || read_all_pipe(stdout_read_handle as HANDLE));
        let stderr_reader = std::thread::spawn(move || read_all_pipe(stderr_read_handle as HANDLE));

        // Wait for process with timeout
        let wait_result = unsafe { WaitForSingleObject(process.raw(), timeout_ms) };
        if wait_result == WAIT_TIMEOUT {
            unsafe {
                TerminateProcess(process.raw(), 0xDEAD);
                WaitForSingleObject(process.raw(), 5000);
            }
            return Err(format!("helper process timed out after {}ms", timeout_ms));
        }
        if wait_result != WAIT_OBJECT_0 {
            let win_err = unsafe { GetLastError() };
            return Err(format!(
                "WaitForSingleObject failed (result={}, GetLastError={})",
                wait_result, win_err
            ));
        }

        let mut exit_code = 1u32;
        unsafe {
            GetExitCodeProcess(process.raw(), &mut exit_code);
        }

        let stdout = stdout_reader
            .join()
            .map_err(|_| "stdout reader panicked")?
            .map_err(|e| format!("stdout read error: {e}"))?;
        let stderr = stderr_reader
            .join()
            .map_err(|_| "stderr reader panicked")?
            .map_err(|e| format!("stderr read error: {e}"))?;

        drop(thread);
        drop(process);

        use std::os::windows::process::ExitStatusExt;
        Ok(Output {
            status: std::process::ExitStatus::from_raw(exit_code),
            stdout,
            stderr,
        })
    }

    /// Launch a process WITHOUT DLL injection (plain CreateProcessW).
    /// Useful for Job Object tests that don't need hooks.
    pub fn launch_plain(
        command: &str,
        args: &[&str],
        creation_flags: u32,
    ) -> Result<(HandleGuard, HandleGuard, u32), String> {
        use windows_sys::Win32::System::Threading::CreateProcessW;

        let mut cmdline = format!("\"{}\"", command);
        for arg in args {
            cmdline.push(' ');
            if arg.contains(' ') {
                cmdline.push('"');
                cmdline.push_str(arg);
                cmdline.push('"');
            } else {
                cmdline.push_str(arg);
            }
        }

        let mut command_line_w = to_wide_null(&cmdline);
        let mut si: STARTUPINFOW = unsafe { std::mem::zeroed() };
        si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };

        let result = unsafe {
            CreateProcessW(
                std::ptr::null(),
                command_line_w.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                creation_flags | CREATE_NO_WINDOW,
                std::ptr::null(),
                std::ptr::null(),
                &si,
                &mut pi,
            )
        };

        if result == 0 {
            let err = unsafe { GetLastError() };
            return Err(format!("CreateProcessW failed (GetLastError={})", err));
        }

        let process = HandleGuard::new(pi.hProcess);
        let thread = HandleGuard::new(pi.hThread);
        Ok((process, thread, pi.dwProcessId))
    }

    /// Wait for a process handle with a timeout. Returns the exit code on
    /// success, or an error message on timeout / failure.
    ///
    /// # Safety
    /// `handle` must be a valid process handle that remains open for the
    /// duration of this call.
    pub unsafe fn wait_process(handle: HANDLE, timeout_ms: u32) -> Result<u32, String> {
        let wait = unsafe { WaitForSingleObject(handle, timeout_ms) };
        if wait == WAIT_TIMEOUT {
            return Err("wait timed out".to_string());
        }
        if wait != WAIT_OBJECT_0 {
            let err = unsafe { GetLastError() };
            return Err(format!(
                "WaitForSingleObject failed (result={}, GetLastError={})",
                wait, err
            ));
        }
        let mut exit_code = 1u32;
        unsafe {
            GetExitCodeProcess(handle, &mut exit_code);
        }
        Ok(exit_code)
    }

    /// Resume a suspended thread.
    ///
    /// # Safety
    /// `thread_handle` must be a valid thread handle that remains open for the
    /// duration of this call.
    pub unsafe fn resume_thread(thread_handle: HANDLE) -> Result<(), String> {
        let result = unsafe { ResumeThread(thread_handle) };
        if result == u32::MAX {
            let err = unsafe { GetLastError() };
            return Err(format!("ResumeThread failed (GetLastError={})", err));
        }
        Ok(())
    }

    /// Check if a process handle is still running (has not exited).
    ///
    /// # Safety
    /// `handle` must be a valid process handle that remains open for the
    /// duration of this call.
    pub unsafe fn is_process_running(handle: HANDLE) -> bool {
        let wait = unsafe { WaitForSingleObject(handle, 0) };
        wait == WAIT_TIMEOUT
    }
}
