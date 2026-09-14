// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// This is a Windows-only test-helper binary (see the `[[bin]]` block in
// `crates/ah-cli/Cargo.toml`). Its stdout writes are the wire signal the
// integration test asserts on (`OPENED=<path>`, `RESOLVED_<label>=<out>`,
// `RESOLVED=<out>`). It runs inside a sandboxed child process with no
// tracing subscriber initialised — same category as the DLL-injection
// shim binaries. Opt out of the workspace-level ban on `println!` at the
// file level rather than lifting it for all of ah-cli.
#![allow(clippy::disallowed_methods)]

//! `get_final_path_probe` — a tiny Win32 helper that exists ONLY to be
//! launched from inside an `ah agent sandbox --fs-snapshots
//! agentharborfs-interpose` test process so the integration tests in
//! `crates/ah-cli/tests/sandbox_workspace_agentharborfs_windows.rs` can pin
//! the `GetFinalPathNameByHandleW` rewrite end-to-end.
//!
//! Usage: `get_final_path_probe.exe <workspace_relative_path> [<flag_set>]`.
//!
//! `<flag_set>` selects the `dwFlags` value the helper passes to
//! `GetFinalPathNameByHandleW`. Accepted values are `dos-normalized`
//! (default), `dos-opened`, `guid-normalized`, `guid-opened`,
//! `nt-normalized`, `nt-opened`, `none-normalized`, `none-opened`, and
//! `all`. The `all` mode prints one `RESOLVED_<form>=...` line per
//! combination.
//!
//! Process flow:
//!   1. `CreateFileW(path)` — under the shim this routes through the
//!      daemon and gets a daemon-proxied HANDLE registered in the
//!      shim's HANDLE map.
//!   2. `GetFinalPathNameByHandleW(handle, dwFlags)` — the shim's
//!      rewrite hook intercepts this and MUST return the original
//!      workspace-side path (the argument that was passed to step 1),
//!      NOT the daemon's backing-store path.
//!   3. Prints `OPENED=<absolute path that was passed to CreateFileW>`.
//!      Single-form modes also print `RESOLVED=<path returned by
//!      GetFinalPathNameByHandleW>`. `all` mode prints:
//!
//!      ```text
//!      RESOLVED_DOS_NORMALIZED=...
//!      RESOLVED_DOS_OPENED=...
//!      RESOLVED_GUID_NORMALIZED=...
//!      RESOLVED_GUID_OPENED=...
//!      RESOLVED_NT_NORMALIZED=...
//!      RESOLVED_NT_OPENED=...
//!      RESOLVED_NONE_NORMALIZED=...
//!      RESOLVED_NONE_OPENED=...
//!      ```
//!   4. Returns 0 on success; non-zero on any Win32 failure.
//!
//! The test parses those lines and asserts each form is shaped correctly
//! AND refers to the workspace-side location (no `AgentHarborFS` or
//! `branch\upper` markers leaking through).

#[cfg(target_os = "windows")]
use std::os::windows::ffi::{OsStrExt, OsStringExt};
#[cfg(target_os = "windows")]
use std::path::PathBuf;

#[cfg(target_os = "windows")]
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, INVALID_HANDLE_VALUE};
#[cfg(target_os = "windows")]
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_NAME_NORMALIZED, FILE_NAME_OPENED, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, GetFinalPathNameByHandleW, OPEN_EXISTING, VOLUME_NAME_DOS,
    VOLUME_NAME_GUID, VOLUME_NAME_NONE, VOLUME_NAME_NT,
};

#[cfg(not(target_os = "windows"))]
fn main() -> std::process::ExitCode {
    std::process::ExitCode::from(1)
}

#[cfg(target_os = "windows")]
fn to_wide(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

/// All eight (volume, name) combinations, in the canonical order used
/// by the `all` mode + the integration test asserter.
#[cfg(target_os = "windows")]
const COMBINATIONS: &[(&str, u32, u32)] = &[
    ("DOS_NORMALIZED", VOLUME_NAME_DOS, FILE_NAME_NORMALIZED),
    ("DOS_OPENED", VOLUME_NAME_DOS, FILE_NAME_OPENED),
    ("GUID_NORMALIZED", VOLUME_NAME_GUID, FILE_NAME_NORMALIZED),
    ("GUID_OPENED", VOLUME_NAME_GUID, FILE_NAME_OPENED),
    ("NT_NORMALIZED", VOLUME_NAME_NT, FILE_NAME_NORMALIZED),
    ("NT_OPENED", VOLUME_NAME_NT, FILE_NAME_OPENED),
    ("NONE_NORMALIZED", VOLUME_NAME_NONE, FILE_NAME_NORMALIZED),
    ("NONE_OPENED", VOLUME_NAME_NONE, FILE_NAME_OPENED),
];

/// Resolve a CLI flag-set selector to a `(label, dwFlags)` pair.
/// Returns `None` if the selector is unknown.
#[cfg(target_os = "windows")]
fn resolve_flag_set(selector: &str) -> Option<(&'static str, u32)> {
    let want = selector.to_ascii_uppercase().replace('-', "_");
    COMBINATIONS
        .iter()
        .find(|(label, _, _)| *label == want)
        .map(|(label, volume, name)| (*label, volume | name))
}

/// Call `GetFinalPathNameByHandleW` for a given handle + flags pair,
/// returning the resolved path or an error message describing the
/// failure (so callers can log per-form failures rather than aborting
/// the whole probe).
#[cfg(target_os = "windows")]
fn final_path(
    handle: windows_sys::Win32::Foundation::HANDLE,
    flags: u32,
) -> Result<String, String> {
    // Two-phase call: first with NULL buffer to learn the required
    // size; then with a heap buffer.  This ALSO pins the shim's
    // "buffer too small → return required-size-INCLUDING-NUL"
    // behavior.
    let needed = unsafe { GetFinalPathNameByHandleW(handle, std::ptr::null_mut(), 0, flags) };
    if needed == 0 {
        let err = unsafe { GetLastError() };
        return Err(format!("probe-size GLE={err}"));
    }
    let mut buf: Vec<u16> = vec![0u16; needed as usize];
    let written =
        unsafe { GetFinalPathNameByHandleW(handle, buf.as_mut_ptr(), buf.len() as u32, flags) };
    if written == 0 || (written as usize) > buf.len() {
        let err = unsafe { GetLastError() };
        return Err(format!(
            "real-call written={written} buf_len={} GLE={err}",
            buf.len()
        ));
    }
    let resolved = std::ffi::OsString::from_wide(&buf[..written as usize]);
    Ok(resolved.to_string_lossy().to_string())
}

#[cfg(target_os = "windows")]
fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 || args.len() > 3 {
        tracing::error!(
            "usage: get_final_path_probe <workspace_relative_path> [<flag_set>]\n\
             flag_set ∈ {{ dos-normalized (default), dos-opened, guid-normalized,\n\
                          guid-opened, nt-normalized, nt-opened, none-normalized,\n\
                          none-opened, all }}"
        );
        return std::process::ExitCode::from(2);
    }
    let rel_path = &args[1];
    let mode = args.get(2).map(String::as_str).unwrap_or("dos-normalized");

    // Resolve to an absolute path FROM THE CURRENT DIRECTORY — when launched
    // by the sandbox we inherit the workspace as cwd. We MUST pass an
    // absolute path to CreateFileW (the shim's path canonicalization only
    // routes paths that resolve under the workspace root).
    let cwd = match std::env::current_dir() {
        Ok(p) => p,
        Err(e) => {
            tracing::error!("current_dir failed: {e}");
            return std::process::ExitCode::from(3);
        }
    };
    let absolute: PathBuf = if std::path::Path::new(rel_path).is_absolute() {
        PathBuf::from(rel_path)
    } else {
        cwd.join(rel_path)
    };
    let absolute_str = absolute.to_string_lossy().to_string();

    // 1) CreateFileW(absolute_path) — the shim should intercept and
    //    return a daemon-proxied HANDLE.
    let wide = to_wide(&absolute_str);
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            0, // DesiredAccess = 0 → metadata-only open
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        let err = unsafe { GetLastError() };
        tracing::error!("CreateFileW({absolute_str:?}) failed: GLE={err}");
        return std::process::ExitCode::from(4);
    }

    // 2) Emit the OPENED= line first so callers can parse incrementally.
    println!("OPENED={absolute_str}");

    let exit_code = if mode == "all" {
        // Walk every combination, emitting one `RESOLVED_<form>=…`
        // (or `RESOLVED_<form>_ERR=…`) line per call.  We DO NOT short-
        // circuit on a per-form failure — the integration test wants
        // to see every form's outcome in one run.
        let mut any_err = false;
        for (label, volume_flag, name_flag) in COMBINATIONS {
            let flags = *volume_flag | *name_flag;
            match final_path(handle, flags) {
                Ok(out) => println!("RESOLVED_{label}={out}"),
                Err(e) => {
                    any_err = true;
                    println!("RESOLVED_{label}_ERR={e}");
                }
            }
        }
        if any_err {
            // Non-zero EXIT but ALL lines emitted, so the test can
            // see which form(s) failed.
            std::process::ExitCode::from(5)
        } else {
            std::process::ExitCode::SUCCESS
        }
    } else {
        // Single-form mode.  Backward-compatible with the original
        // M3.6 probe (which took only the path arg and printed a
        // bare `RESOLVED=` line for DOS|NORMALIZED).
        let (_label, dw_flags) = match resolve_flag_set(mode) {
            Some(pair) => pair,
            None => {
                tracing::error!("unknown flag_set: {mode}");
                unsafe { CloseHandle(handle) };
                return std::process::ExitCode::from(7);
            }
        };
        match final_path(handle, dw_flags) {
            Ok(out) => {
                println!("RESOLVED={out}");
                std::process::ExitCode::SUCCESS
            }
            Err(e) => {
                tracing::error!("GetFinalPathNameByHandleW failed: {e}");
                std::process::ExitCode::from(6)
            }
        }
    };

    unsafe { CloseHandle(handle) };
    exit_code
}
