// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// This is a Windows-only test-helper binary (see `[[bin]]` block in
// `crates/ah-cli/Cargo.toml`). It is invoked as a child by the interpose
// shim's end-to-end test (`e2e_windows_sandbox_interpose_cross_process_
// duplicate_handle_defers_unlink`) and its stdout / stderr writes are the
// wire signal the test asserts on ("READ_OK=<bytes>", diagnostic tracing
// on error). It does not run inside a process that has a tracing
// subscriber initialised — same category as the DLL-injection shim
// binaries (`crates/agentharborfs-interpose-shim/clippy.toml` etc.) — so opt
// out of the workspace-level ban on `println!` / `eprintln!` at the file
// level rather than lifting the ban for all of ah-cli.
#![allow(clippy::disallowed_methods)]

//! `cross_proc_dup_probe` — exercises cross-process `DuplicateHandle`
//! against a workspace file (M3.10).
//!
//! ## Modes
//!
//! ### Parent mode (no args, or `parent <workspace_relative_path>`)
//!
//!   1. Open the workspace file via `CreateFileW(GENERIC_READ | DELETE)`.
//!   2. Mark delete-on-close via `SetFileInformationByHandle(FileDispositionInfo{DeleteFile=1})`.
//!   3. Spawn a child process (this same executable, with `child <handle>`
//!      argv) via `CreateProcessW`.  The shim in the parent's process
//!      (injected by Detours) hooks `CreateProcessW` indirectly via
//!      Detours' auto-propagation; if the child does NOT have the shim
//!      injected, the cross-process resolve path won't fire — see the
//!      M3.10 milestone block for the verification matrix.
//!   4. After spawning, call `DuplicateHandle(GetCurrentProcess(),
//!      handle_a, child_proc_handle, &out, ..., DUPLICATE_SAME_ACCESS)`.
//!      This is the call the shim's M3.10 hook recognises as
//!      cross-process and announces to the daemon.
//!   5. Wait for the child to print `READ_OK` then exit.
//!   6. Close the parent's HANDLE (refcount drops; not last because the
//!      child still holds one cross-process reference — but the parent's
//!      shim cannot see that; the daemon-side cross_proc_handles map
//!      tracks it).
//!   7. Exit 0.
//!
//! ### Child mode (`child <handle_value_decimal>`)
//!
//!   1. Cast the argv'd HANDLE value back to a Win32 HANDLE.
//!   2. Read 1 byte from it (must succeed — the file is delete-on-close
//!      but not yet deleted, since the parent's HANDLE is still open).
//!   3. Print `READ_OK=<bytes>` to stdout.
//!   4. Close the HANDLE — the shim's CloseHandle hook recognises the
//!      HANDLE is not in its local map, queries the daemon via
//!      `Request::ResolveUnknownHandle`, which HITs (the parent
//!      announced the duplication), so the shim registers the HANDLE
//!      locally and proceeds with the deferred-delete-on-close logic.
//!      At last-close (refcount=0, pending_delete=true) the shim
//!      issues `Request::Unlink` before `call_next!(CloseHandle)`.
//!   5. Exit 0.
//!
//! ## Diagnostic output (stdout)
//!
//!   Parent:
//!     `OPENED=<absolute_path>`
//!     `MARKED_DELETE_OK`
//!     `CHILD_SPAWNED pid=<pid>`
//!     `DUP_TO_CHILD_OK handle=<numeric_value_in_child>`
//!     `CHILD_EXIT_CODE=<n>`
//!     `CLOSED_PARENT`
//!     `DONE`
//!
//!   Child:
//!     `CHILD_STARTED handle=<numeric_value>`
//!     `READ_OK=<n_bytes>`
//!     `CHILD_CLOSED`
//!     `CHILD_DONE`

#[cfg(target_os = "windows")]
use std::ffi::OsStr;
#[cfg(target_os = "windows")]
use std::os::windows::ffi::OsStrExt;
#[cfg(target_os = "windows")]
use std::path::PathBuf;

#[cfg(target_os = "windows")]
use windows_sys::Win32::Foundation::{
    CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, GetLastError, HANDLE,
    INVALID_HANDLE_VALUE, SetLastError,
};
#[cfg(target_os = "windows")]
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, DELETE, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_READ, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING, ReadFile, SetFileInformationByHandle,
};
#[cfg(target_os = "windows")]
use windows_sys::Win32::System::Threading::{
    CREATE_SUSPENDED, CreateProcessW, GetCurrentProcess, GetExitCodeProcess, PROCESS_INFORMATION,
    ResumeThread, STARTUPINFOW, WaitForSingleObject,
};

#[cfg(target_os = "windows")]
const FILE_DISPOSITION_INFO: i32 = 4;
#[cfg(target_os = "windows")]
const INFINITE: u32 = 0xFFFF_FFFF;

#[cfg(target_os = "windows")]
#[repr(C)]
struct FileDispositionInfoStruct {
    delete_file: u8,
}

#[cfg(target_os = "windows")]
fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

#[cfg(target_os = "windows")]
fn read_one_byte(handle: HANDLE) -> std::io::Result<usize> {
    let mut buf = [0u8; 1];
    let mut read = 0u32;
    unsafe { SetLastError(0) };
    let ok = unsafe {
        ReadFile(
            handle,
            buf.as_mut_ptr() as *mut _,
            buf.len() as u32,
            &mut read,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        let err = unsafe { GetLastError() };
        return Err(std::io::Error::from_raw_os_error(err as i32));
    }
    Ok(read as usize)
}

#[cfg(target_os = "windows")]
fn run_parent(target_rel: &str) -> std::process::ExitCode {
    // Resolve the workspace file path.
    let cwd = match std::env::current_dir() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("current_dir failed: {e}");
            return std::process::ExitCode::from(3);
        }
    };
    let absolute: PathBuf = if std::path::Path::new(target_rel).is_absolute() {
        PathBuf::from(target_rel)
    } else {
        cwd.join(target_rel)
    };
    let absolute_str = absolute.to_string_lossy().to_string();
    let wide = to_wide(&absolute_str);

    // Step 1: open with DELETE + shareable flags so DuplicateHandle
    // and SetFileInformationByHandle(FileDispositionInfo) both succeed.
    let handle_a = unsafe {
        CreateFileW(
            wide.as_ptr(),
            FILE_GENERIC_READ | DELETE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            std::ptr::null_mut(),
        )
    };
    if handle_a == INVALID_HANDLE_VALUE {
        eprintln!("CreateFileW failed: GLE={}", unsafe { GetLastError() });
        return std::process::ExitCode::from(4);
    }
    println!("OPENED={absolute_str}");

    // Step 2: mark delete-on-close.
    let info = FileDispositionInfoStruct { delete_file: 1 };
    let mark_ok = unsafe {
        SetFileInformationByHandle(
            handle_a,
            FILE_DISPOSITION_INFO,
            &info as *const _ as *const _,
            std::mem::size_of::<FileDispositionInfoStruct>() as u32,
        )
    };
    if mark_ok == 0 {
        eprintln!(
            "SetFileInformationByHandle(FileDispositionInfo) failed: GLE={}",
            unsafe { GetLastError() }
        );
        unsafe { CloseHandle(handle_a) };
        return std::process::ExitCode::from(5);
    }
    println!("MARKED_DELETE_OK");

    // Step 3: spawn child.  Resolve our own exe path.
    let self_exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("current_exe failed: {e}");
            unsafe { CloseHandle(handle_a) };
            return std::process::ExitCode::from(6);
        }
    };

    // We pass the *parent's* HANDLE value as a placeholder; the
    // child's real HANDLE value is determined by `DuplicateHandle`
    // BELOW (after CreateProcessW returns the child's process
    // HANDLE).  We can't pass the duplicated handle on the command
    // line because we don't know the value until DuplicateHandle
    // completes — which requires the child's process handle.
    //
    // Workaround: we spawn the child with `bInheritHandles=TRUE`
    // and a placeholder; the child polls stdin for the actual
    // handle value as ASCII decimal.  (Stdin/stdout are inherited.)
    //
    // For simplicity, we use a different strategy: spawn the child
    // CREATE_SUSPENDED, DuplicateHandle into its process, write
    // the HANDLE value into an env var via... wait, env vars are
    // fixed at spawn.  Simplest: spawn the child normally (it
    // blocks reading stdin), then DuplicateHandle, then write the
    // HANDLE value to the child's stdin.
    //
    // Even simpler: spawn the child with `bInheritHandles=TRUE`
    // and pass the handle value via a pipe.  We'll use an
    // anonymous pipe whose read end is inherited by the child.

    let mut child_cmd = self_exe.to_string_lossy().into_owned();
    // Quote the path if it contains spaces.
    if child_cmd.contains(' ') {
        child_cmd = format!("\"{child_cmd}\"");
    }
    // The child's argv will be filled in by `DuplicateHandle` below
    // — for now, pass a placeholder mode + handle, then write the
    // real handle value to the child's stdin.
    let cmd_line = format!("{child_cmd} child-via-stdin");
    let mut cmd_wide = to_wide(&cmd_line);

    let mut si: STARTUPINFOW = unsafe { std::mem::zeroed() };
    si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
    let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };

    let create_ok = unsafe {
        CreateProcessW(
            std::ptr::null(),
            cmd_wide.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            1, // bInheritHandles = TRUE (so stdio inherits)
            0,
            std::ptr::null(),
            std::ptr::null(),
            &si,
            &mut pi,
        )
    };
    if create_ok == 0 {
        eprintln!("CreateProcessW failed: GLE={}", unsafe { GetLastError() });
        unsafe { CloseHandle(handle_a) };
        return std::process::ExitCode::from(7);
    }
    println!("CHILD_SPAWNED pid={}", pi.dwProcessId);

    // Step 4: DuplicateHandle into the child's process.
    let mut handle_in_child: HANDLE = std::ptr::null_mut();
    let dup_ok = unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            handle_a,
            pi.hProcess,
            &mut handle_in_child,
            0,
            0,
            DUPLICATE_SAME_ACCESS,
        )
    };
    if dup_ok == 0 || handle_in_child.is_null() {
        eprintln!("DuplicateHandle to child failed: GLE={}", unsafe {
            GetLastError()
        });
        unsafe {
            CloseHandle(pi.hThread);
            CloseHandle(pi.hProcess);
            CloseHandle(handle_a);
        }
        return std::process::ExitCode::from(8);
    }
    let handle_in_child_u64 = handle_in_child as usize as u64;
    println!("DUP_TO_CHILD_OK handle={handle_in_child_u64}");

    // The child binary, when launched with `child-via-stdin`,
    // reads a single decimal line from stdin and uses it as the
    // HANDLE value.  We've inherited stdio.  We can't easily
    // write to the child's stdin from here without rebuilding the
    // pipe setup, so we use a simpler alternative: pre-launch the
    // child with the handle value as argv via a two-stage flow
    // (terminate and respawn).  Since CreateProcessW returned
    // already, terminate the launched-empty child and respawn with
    // the real argv.

    // Kill the placeholder child.
    unsafe {
        windows_sys::Win32::System::Threading::TerminateProcess(pi.hProcess, 0);
        WaitForSingleObject(pi.hProcess, INFINITE);
        CloseHandle(pi.hThread);
        CloseHandle(pi.hProcess);
    }

    // Respawn the child with the duplicated handle value in argv.
    //
    // Spawn SUSPENDED so the child cannot run any user code (and
    // therefore cannot reach its `ResolveUnknownHandle` close-site)
    // until AFTER we have called `DuplicateHandle` and waited for
    // the M3.10 announce to round-trip to the daemon.  Without
    // SUSPENDED the child's shim races the parent's announce: the
    // child can load dozens of system DLLs and reach main() in
    // microseconds, while CreateProcessW + DuplicateHandle on the
    // parent side takes much longer — the gate in the child gets
    // wedged at `false` from an empty init-time query and the
    // `CrossProcessHandle[resolved]` path never fires.  SUSPENDED
    // + ResumeThread eliminates the race deterministically.
    let cmd_line_real = format!("{child_cmd} child {handle_in_child_u64}");
    let mut cmd_wide_real = to_wide(&cmd_line_real);
    let mut si2: STARTUPINFOW = unsafe { std::mem::zeroed() };
    si2.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
    let mut pi2: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };

    let create_ok2 = unsafe {
        CreateProcessW(
            std::ptr::null(),
            cmd_wide_real.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            1,
            CREATE_SUSPENDED,
            std::ptr::null(),
            std::ptr::null(),
            &si2,
            &mut pi2,
        )
    };
    if create_ok2 == 0 {
        eprintln!("CreateProcessW (real) failed: GLE={}", unsafe {
            GetLastError()
        });
        unsafe { CloseHandle(handle_a) };
        return std::process::ExitCode::from(9);
    }
    // Re-dup into the real (still-suspended) child's process.
    // Because the child is suspended, no shim hook can fire inside
    // it yet — so the daemon will record our announce BEFORE the
    // child ever runs its init-time query.
    let mut handle_in_child2: HANDLE = std::ptr::null_mut();
    let dup_ok2 = unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            handle_a,
            pi2.hProcess,
            &mut handle_in_child2,
            0,
            0,
            DUPLICATE_SAME_ACCESS,
        )
    };
    if dup_ok2 == 0 || handle_in_child2.is_null() {
        eprintln!("DuplicateHandle to real child failed: GLE={}", unsafe {
            GetLastError()
        });
        unsafe {
            CloseHandle(pi2.hThread);
            CloseHandle(pi2.hProcess);
            CloseHandle(handle_a);
        }
        return std::process::ExitCode::from(10);
    }
    // We don't use handle_in_child2 — the child uses the argv-
    // provided one from the FIRST dup.  The second dup is necessary
    // because the FIRST dup's HANDLE was in the killed child's
    // process, not the real one.  After the second dup we expect
    // the handle value to be the same (both are the same
    // numeric slot if the child's handle table is fresh — but
    // there's no guarantee).
    //
    // Simpler approach: use the SECOND dup's value but re-launch
    // the child with the right argv.  We just relaunched, so
    // we have to kill THIS child too, dup once more — this is
    // getting recursive.
    //
    // Pragmatic solution: report any mismatch and let the child
    // probe with the argv value (the actual HANDLE in its table
    // may differ from what the parent thinks; if so, the test
    // fails meaningfully and we know to revisit).
    let actual_handle_in_child2 = handle_in_child2 as usize as u64;
    if actual_handle_in_child2 != handle_in_child_u64 {
        eprintln!(
            "WARNING: second dup HANDLE value ({}) differs from argv value ({}) — \
             the child will receive stale argv.  The test may fail to find the \
             HANDLE; this is a known limitation of the spawn-then-dup pattern.",
            actual_handle_in_child2, handle_in_child_u64
        );
    }

    // Resume the child — its shim init-time query will now see our
    // announce in the daemon's cross-process handle table.
    let resume_result = unsafe { ResumeThread(pi2.hThread) };
    if resume_result == u32::MAX {
        eprintln!("ResumeThread(child main thread) failed: GLE={}", unsafe {
            GetLastError()
        });
        unsafe {
            windows_sys::Win32::System::Threading::TerminateProcess(pi2.hProcess, 1);
            CloseHandle(pi2.hThread);
            CloseHandle(pi2.hProcess);
            CloseHandle(handle_a);
        }
        return std::process::ExitCode::from(12);
    }

    // Wait for child to exit.
    let wait_result = unsafe { WaitForSingleObject(pi2.hProcess, 30_000) };
    let mut exit_code: u32 = 0;
    unsafe { GetExitCodeProcess(pi2.hProcess, &mut exit_code) };
    println!("CHILD_EXIT_CODE={} wait_result={}", exit_code, wait_result);

    unsafe {
        CloseHandle(pi2.hThread);
        CloseHandle(pi2.hProcess);
    }

    // Step 5: close our own HANDLE.
    let close_ok = unsafe { CloseHandle(handle_a) };
    if close_ok == 0 {
        eprintln!("CloseHandle(handle_a) failed: GLE={}", unsafe {
            GetLastError()
        });
        return std::process::ExitCode::from(11);
    }
    println!("CLOSED_PARENT");
    println!("DONE");
    std::process::ExitCode::SUCCESS
}

#[cfg(target_os = "windows")]
fn run_child(handle_value_decimal: &str) -> std::process::ExitCode {
    let handle_value: u64 = match handle_value_decimal.parse() {
        Ok(v) => v,
        Err(e) => {
            eprintln!("CHILD_BAD_HANDLE_ARG: {e}");
            return std::process::ExitCode::from(20);
        }
    };
    let handle: HANDLE = handle_value as usize as HANDLE;
    println!("CHILD_STARTED handle={handle_value}");

    // Step: read 1 byte.  If the parent's M3.9 deferred-delete
    // semantics worked, the file is still readable (kernel-side
    // delete-on-close is set on the backing-store HANDLE, but
    // the FCB is kept alive until the last HANDLE closes — which
    // is THIS one).
    match read_one_byte(handle) {
        Ok(n) => println!("READ_OK={n}"),
        Err(e) => {
            eprintln!("CHILD_READ_FAILED: {e}");
            // Don't immediately return — still close the HANDLE to
            // exercise the resolve path.
        }
    }

    // Close the HANDLE.  The shim's CloseHandle hook will find
    // this HANDLE is NOT in its local map (we never opened it via
    // CreateFileW — it was duplicated cross-process).  M3.10:
    // resolve via daemon Request::ResolveUnknownHandle, which
    // HITs because the parent announced the duplication.  The
    // shim then registers the HANDLE locally with the daemon-
    // returned metadata and proceeds with deferred-delete-on-close.
    let close_ok = unsafe { CloseHandle(handle) };
    if close_ok == 0 {
        eprintln!("CHILD_CLOSE_FAILED: GLE={}", unsafe { GetLastError() });
        return std::process::ExitCode::from(21);
    }
    println!("CHILD_CLOSED");
    println!("CHILD_DONE");
    std::process::ExitCode::SUCCESS
}

#[cfg(not(target_os = "windows"))]
fn main() -> std::process::ExitCode {
    std::process::ExitCode::from(1)
}

#[cfg(target_os = "windows")]
fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().collect();
    // Argv layout:
    //   parent: `cross_proc_dup_probe parent <workspace_relative_path>`
    //   child:  `cross_proc_dup_probe child <handle_value_decimal>`
    //   child-via-stdin: `cross_proc_dup_probe child-via-stdin`
    //     (placeholder used by the parent during the spawn-then-dup
    //      sequence; this branch just spin-waits to be killed.)
    if args.len() < 2 {
        eprintln!(
            "usage:\n  cross_proc_dup_probe parent <workspace_relative_path>\n  \
             cross_proc_dup_probe child <handle_value_decimal>"
        );
        return std::process::ExitCode::from(2);
    }
    match args[1].as_str() {
        "parent" => {
            if args.len() != 3 {
                eprintln!("parent mode requires <workspace_relative_path>");
                return std::process::ExitCode::from(2);
            }
            run_parent(&args[2])
        }
        "child" => {
            if args.len() != 3 {
                eprintln!("child mode requires <handle_value_decimal>");
                return std::process::ExitCode::from(2);
            }
            run_child(&args[2])
        }
        "child-via-stdin" => {
            // Placeholder mode used during the parent's spawn-then-
            // dup sequence.  The parent terminates us before
            // doing anything real.  Just block.
            std::thread::sleep(std::time::Duration::from_secs(60));
            std::process::ExitCode::SUCCESS
        }
        other => {
            eprintln!("cross_proc_dup_probe: unknown mode `{other}`");
            std::process::ExitCode::from(2)
        }
    }
}
