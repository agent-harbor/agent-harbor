// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! NtResumeThread hook — force-injects the shim DLL into children
//! whose entry point Detours' standard injection cannot reach.
//!
//! ## Why this exists
//!
//! `crates/agentharborfs-interpose-shim/src/windows/process_hooks.rs` hooks
//! `CreateProcessW/A` and routes spawns through
//! `DetourCreateProcessWithDllsW`, which writes a stub at the child's PE
//! entry point so the shim DLL is `LoadLibrary`-loaded BEFORE the child's
//! `main` runs.  That works for normal Windows children.
//!
//! It does NOT work for Cygwin/MSYS2 `bash`, which implements POSIX
//! `fork()` by:
//!
//!   1. `CreateProcessW(CREATE_SUSPENDED, bash.exe)` — we hook this and
//!      install the standard entry-point injection stub.
//!   2. `ReadProcessMemory` of own address space → `WriteProcessMemory`
//!      into the child — this overwrites the entry-point stub Detours
//!      installed in step 1.
//!   3. `SetThreadContext` redirects the child's main-thread IP from the
//!      PE entry point to the cygwin1 fork-resume point.
//!   4. `NtResumeThread(child main thread)` — the child resumes inside
//!      cygwin1's fork-restore code, bypassing the PE entry point
//!      entirely and never running Detours' injection stub.  Our shim
//!      DLL is never loaded; `DllMain` never runs in the child; the hook
//!      trampolines our parent installed in kernel32/ntdll are NOT
//!      copied (those are read-only image pages backed by the page
//!      cache, not part of the writable region Cygwin copies).
//!
//! The result observed in the bench-nim repro (May 2026): every gcc /
//! ld / sh / sed process spawned from a bash subshell runs with **zero**
//! AgentHarborFS coverage.  gcc's `gcc -o ../bin/nim ...` link writes straight
//! to NTFS, the file lands on host disk, but the post-build `[ -x
//! bin/nim ]` probe — which runs in the original (shim'd) bash — goes
//! through AgentHarborFS overlay enumeration that only sees files AgentHarborFS
//! tracks, missing the host-only write.  Net effect: gcc reports
//! success, the file appears to exist, but every subsequent
//! overlay-mediated read can't find it.  See
//! `memory/project_interpose_cygwin_fork_gap.md` for the full
//! diagnostic narrative.
//!
//! ## How we fix it
//!
//! Hook `NtResumeThread`.  For every cross-process resume to a PID we
//! have not yet injected into, force-load the shim DLL via
//! `CreateRemoteThread(child, LoadLibraryW, dll_path_in_remote_memory)`
//! BEFORE forwarding the resume to the real ntdll entry point.  The
//! `CreateRemoteThread` spawns a fresh thread inside the child that runs
//! `LoadLibraryW` to completion (DllMain → ctor → init → hook attach)
//! while the child's main thread is still suspended.  We wait for the
//! loader thread to exit, then let the real `NtResumeThread` proceed —
//! by which point the child's kernel32/ntdll trampolines are in place
//! and every subsequent file I/O is intercepted.
//!
//! ## Per-PID idempotency
//!
//! `NtResumeThread` is called many times per process (every thread
//! resume after a suspension).  We maintain a per-parent `HashSet<u32>`
//! of PIDs we have already attempted to inject into so we pay the
//! CreateRemoteThread + WaitForSingleObject + LoadLibrary cost at most
//! once per child PID.  The set is populated optimistically before the
//! injection runs (treat "already-attempted" the same as "succeeded")
//! so a failed injection doesn't cause repeated retries on every thread
//! resume.

#![allow(non_snake_case)]
// `mod.rs` declares some of the same kernel32 functions (e.g. CloseHandle)
// with a `usize` HANDLE shape against the legacy `parent_pid` snapshot
// code.  The two declarations point at the same C symbol — Rust just
// warns because the signature ascription differs.  Both shapes ABI-pass
// identically on Windows x64 (HANDLE is a pointer = usize sized).
#![allow(clashing_extern_declarations)]
// The Resume*-hook scaffolding (FFI bindings + helpers) is dead code
// today because we discovered empirically that MSYS2 bash spawns its
// children WITHOUT a CREATE_SUSPENDED + ResumeThread sync round-trip,
// so no resume hook ever fires.  Kept compiled for a follow-up fix
// (SuspendThread-coordinated injection); see module doc.
#![allow(dead_code)]

use std::collections::HashSet;
use std::ffi::{CString, c_void};
use std::sync::{Mutex, OnceLock};

use windows_sys::Win32::Foundation::HANDLE;

use super::log::{Outcome, log_hook_str};

// ─── FFI ──────────────────────────────────────────────────────────────────

// NTSTATUS-returning thread-info / process-info APIs from ntdll, plus
// the Win32 surfaces we use to do the cross-process LoadLibrary dance.
// We declare these as raw extern blocks rather than going through
// windows-sys because the latter forces specific HANDLE / PCSTR newtypes
// that fight the `*mut c_void` and `*const u8` shapes our injection code
// passes around.

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtQueryInformationThread(
        ThreadHandle: HANDLE,
        ThreadInformationClass: u32,
        ThreadInformation: *mut c_void,
        ThreadInformationLength: u32,
        ReturnLength: *mut u32,
    ) -> i32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcessId() -> u32;
    fn GetLastError() -> u32;
    fn GetModuleHandleW(lpModuleName: *const u16) -> *mut c_void;
    fn GetProcAddress(hModule: *mut c_void, lpProcName: *const u8) -> *mut c_void;
    fn OpenProcess(dwDesiredAccess: u32, bInheritHandle: i32, dwProcessId: u32) -> HANDLE;
    fn CloseHandle(hObject: HANDLE) -> i32;
    fn VirtualAllocEx(
        hProcess: HANDLE,
        lpAddress: *mut c_void,
        dwSize: usize,
        flAllocationType: u32,
        flProtect: u32,
    ) -> *mut c_void;
    fn VirtualFreeEx(
        hProcess: HANDLE,
        lpAddress: *mut c_void,
        dwSize: usize,
        dwFreeType: u32,
    ) -> i32;
    fn WriteProcessMemory(
        hProcess: HANDLE,
        lpBaseAddress: *mut c_void,
        lpBuffer: *const c_void,
        nSize: usize,
        lpNumberOfBytesWritten: *mut usize,
    ) -> i32;
    fn CreateRemoteThread(
        hProcess: HANDLE,
        lpThreadAttributes: *const c_void,
        dwStackSize: usize,
        lpStartAddress: *const c_void,
        lpParameter: *mut c_void,
        dwCreationFlags: u32,
        lpThreadId: *mut u32,
    ) -> HANDLE;
    fn WaitForSingleObject(hHandle: HANDLE, dwMilliseconds: u32) -> u32;
    fn GetExitCodeThread(hThread: HANDLE, lpExitCode: *mut u32) -> i32;
    fn K32EnumProcessModulesEx(
        hProcess: HANDLE,
        lphModule: *mut *mut c_void,
        cb: u32,
        lpcbNeeded: *mut u32,
        dwFilterFlag: u32,
    ) -> i32;
    fn K32GetModuleFileNameExW(
        hProcess: HANDLE,
        hModule: *mut c_void,
        lpFilename: *mut u16,
        nSize: u32,
    ) -> u32;
}

// ─── Constants ────────────────────────────────────────────────────────────

// ThreadBasicInformation class index for NtQueryInformationThread.
const THREAD_BASIC_INFORMATION: u32 = 0;

const PROCESS_CREATE_THREAD: u32 = 0x0002;
const PROCESS_QUERY_INFORMATION: u32 = 0x0400;
const PROCESS_VM_OPERATION: u32 = 0x0008;
const PROCESS_VM_WRITE: u32 = 0x0020;
const PROCESS_VM_READ: u32 = 0x0010;
const INJECT_ACCESS_RIGHTS: u32 = PROCESS_CREATE_THREAD
    | PROCESS_QUERY_INFORMATION
    | PROCESS_VM_OPERATION
    | PROCESS_VM_WRITE
    | PROCESS_VM_READ;

const MEM_COMMIT: u32 = 0x1000;
const MEM_RESERVE: u32 = 0x2000;
const MEM_RELEASE: u32 = 0x8000;
const PAGE_READWRITE: u32 = 0x04;

const WAIT_OBJECT_0: u32 = 0;
const WAIT_TIMEOUT: u32 = 0x102;

const LIST_MODULES_ALL: u32 = 0x03;

const STATUS_SUCCESS: i32 = 0;

// ─── ThreadBasicInformation layout ────────────────────────────────────────

#[repr(C)]
struct ClientId {
    unique_process: usize, // HANDLE-shaped PID
    unique_thread: usize,  // HANDLE-shaped TID
}

#[repr(C)]
struct ThreadBasicInformation {
    exit_status: i32,
    teb_base_address: *mut c_void,
    client_id: ClientId,
    affinity_mask: usize,
    priority: i32,
    base_priority: i32,
}

// ─── Injection state ──────────────────────────────────────────────────────

static INJECTED_PIDS: OnceLock<Mutex<HashSet<u32>>> = OnceLock::new();

fn injected_pids() -> &'static Mutex<HashSet<u32>> {
    INJECTED_PIDS.get_or_init(|| Mutex::new(HashSet::new()))
}

/// Returns true if `pid` was not already marked, atomically marking it.
/// We mark optimistically (before the injection runs) so a failure does
/// not cause us to retry on every subsequent resume of the same child.
fn claim_pid(pid: u32) -> bool {
    let mut guard = match injected_pids().lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    guard.insert(pid)
}

// ─── Helpers ──────────────────────────────────────────────────────────────

fn wide_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Resolve the PID of the process owning the thread referenced by
/// `thread_handle`.  Returns `None` if the query fails (e.g. the caller
/// only has THREAD_RESUME rights, which is enough to resume but not to
/// query basic information).
fn thread_owner_pid(thread_handle: HANDLE) -> Option<u32> {
    if thread_handle.is_null() {
        return None;
    }
    let mut info = ThreadBasicInformation {
        exit_status: 0,
        teb_base_address: std::ptr::null_mut(),
        client_id: ClientId {
            unique_process: 0,
            unique_thread: 0,
        },
        affinity_mask: 0,
        priority: 0,
        base_priority: 0,
    };
    let mut returned: u32 = 0;
    let status = unsafe {
        NtQueryInformationThread(
            thread_handle,
            THREAD_BASIC_INFORMATION,
            &mut info as *mut _ as *mut c_void,
            std::mem::size_of::<ThreadBasicInformation>() as u32,
            &mut returned,
        )
    };
    if status != STATUS_SUCCESS {
        return None;
    }
    // ClientId.UniqueProcess is HANDLE-shaped on the wire; the low 32
    // bits are the PID.  (On 64-bit Windows the upper bits are always
    // zero for thread/process IDs.)
    Some(info.client_id.unique_process as u32)
}

/// Returns true if any of `dll_paths` is already loaded in the target
/// process.  We compare by basename (case-insensitive) to dodge
/// short-name / long-name / SYMLINK-versus-real-target mismatches.
fn dll_already_loaded(process_handle: HANDLE, dll_paths: &[CString]) -> bool {
    let wanted: Vec<String> = dll_paths
        .iter()
        .filter_map(|p| {
            let s = p.to_str().ok()?;
            std::path::Path::new(s).file_name().map(|n| n.to_string_lossy().to_lowercase())
        })
        .collect();
    if wanted.is_empty() {
        return false;
    }

    // First call: probe for the byte count we need.
    let mut cb_needed: u32 = 0;
    let _ = unsafe {
        K32EnumProcessModulesEx(
            process_handle,
            std::ptr::null_mut(),
            0,
            &mut cb_needed,
            LIST_MODULES_ALL,
        )
    };
    if cb_needed == 0 {
        return false;
    }

    let count = cb_needed as usize / std::mem::size_of::<*mut c_void>();
    let mut modules: Vec<*mut c_void> = vec![std::ptr::null_mut(); count + 16];
    let mut returned: u32 = 0;
    let ok = unsafe {
        K32EnumProcessModulesEx(
            process_handle,
            modules.as_mut_ptr(),
            (modules.len() * std::mem::size_of::<*mut c_void>()) as u32,
            &mut returned,
            LIST_MODULES_ALL,
        )
    };
    if ok == 0 {
        return false;
    }
    let real_count = (returned as usize / std::mem::size_of::<*mut c_void>()).min(modules.len());
    let mut buf = vec![0u16; 1024];
    for &hmod in &modules[..real_count] {
        if hmod.is_null() {
            continue;
        }
        let len = unsafe {
            K32GetModuleFileNameExW(process_handle, hmod, buf.as_mut_ptr(), buf.len() as u32)
        };
        if len == 0 {
            continue;
        }
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        let base = std::path::Path::new(&path)
            .file_name()
            .map(|n| n.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        if wanted.iter().any(|w| w == &base) {
            return true;
        }
    }
    false
}

/// Disabled: see comment.  This DOES inject correctly into the child
/// but crashes during the child's Cygwin fork-restore because init()
/// runs concurrently with state restoration.  Needs proper
/// SuspendThread-coordinated injection, see resume_hook.rs notes.
#[allow(dead_code)]
fn call_init_remote(process_handle: HANDLE) -> Result<(), String> {
    // `init()` returns (); ThreadProc expects `fn(*mut c_void) -> u32`.
    // The Rust ABI for `pub fn init()` is "Rust" which is NOT what
    // CreateRemoteThread expects.  Use a `#[unsafe(no_mangle)] extern
    // "system"` wrapper exposed below.
    let start_addr = agentharborfs_force_init_in_remote as *const c_void;
    if start_addr.is_null() {
        return Err("agentharborfs_force_init_in_remote address is null".into());
    }
    let thread = unsafe {
        CreateRemoteThread(
            process_handle,
            std::ptr::null(),
            0,
            start_addr,
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
        )
    };
    if thread.is_null() {
        let gle = unsafe { GetLastError() };
        return Err(format!("CreateRemoteThread(init) failed: gle={gle}"));
    }
    let wait = unsafe { WaitForSingleObject(thread, 30_000) };
    let exit_code: u32 = if wait == WAIT_OBJECT_0 {
        let mut code: u32 = 0;
        let _ = unsafe { GetExitCodeThread(thread, &mut code) };
        code
    } else {
        0
    };
    unsafe { CloseHandle(thread) };
    if wait != WAIT_OBJECT_0 {
        return Err(format!("WaitForSingleObject(init) wait={wait:#x}"));
    }
    if exit_code != AGENTHARBORFS_FORCE_INIT_OK {
        return Err(format!(
            "agentharborfs_force_init_in_remote exit_code={exit_code:#x}"
        ));
    }
    Ok(())
}

const AGENTHARBORFS_FORCE_INIT_OK: u32 = 0xA0_FE_15_17; // arbitrary marker

/// Thread-proc-shaped wrapper around the shim's `init()` so it can be
/// passed as the start routine to `CreateRemoteThread`.  Marked
/// `extern "system"` (= `__stdcall` on x86, plain on x64) to match the
/// Win32 `LPTHREAD_START_ROUTINE` ABI.
///
/// `#[no_mangle]` keeps the symbol name stable so we can confirm via
/// `dumpbin /exports` that it's exported and at the expected address.
#[unsafe(no_mangle)]
unsafe extern "system" fn agentharborfs_force_init_in_remote(_param: *mut c_void) -> u32 {
    // Re-enter the shim's init path.  `init()` is idempotent —
    // `PAYLOAD_DLLS` is an `OnceLock`, hook attach flags are atomics,
    // and `attach_msvcrt_hooks` early-outs on a global atomic.  Safe to
    // call a second (or millionth) time.
    super::init();
    AGENTHARBORFS_FORCE_INIT_OK
}

/// CreateRemoteThread(LoadLibraryW, dll_path) into `process_handle` and
/// wait for the loader thread to exit.  Returns `Ok(())` if at least one
/// DLL loaded; otherwise an Err describing the first failure.
///
/// CAVEAT: For Cygwin/MSYS2-forked children, this path "succeeds" in
/// the API sense — `LoadLibraryW` returns a non-NULL HMODULE — but
/// `DllMain` does NOT run, because Cygwin's `fork_copy` has populated
/// the child's PEB module list with the parent's modules (including our
/// shim DLL) at the same base addresses, so `LoadLibraryW` finds the
/// shim DLL "already loaded" and just bumps the refcount.  Our `ctor`s
/// never fire in the child, hooks stay un-attached, and grandchildren
/// spawned by the child run without the shim.
///
/// Fixing this fully requires either:
///   1. Re-running `DllMain` in the child via a side path (e.g.
///      `CreateRemoteThread` against our own `init()` address, which
///      Cygwin's fork-copy guarantees is identical in the child).  An
///      initial attempt at this approach (call_init_remote) segfaulted
///      because the child runs init() concurrently with Cygwin's own
///      fork-restore.
///   2. A kernel-mode minifilter — fundamentally different
///      architecture, out of scope here.
///
/// Kept as a best-effort backstop: even though hooks don't install for
/// Cygwin-forked children, the path DOES help for non-fork descendants
/// where Detours' entry-point injection works normally.
fn load_libraries_remote(process_handle: HANDLE, dll_paths: &[CString]) -> Result<(), String> {
    // LoadLibraryW lives in kernel32.dll, which is at the SAME base
    // across all processes on a given Windows installation (KnownDlls).
    // Resolving the pointer in our own process gives the address that
    // is valid in the remote process as well — no remote module
    // enumeration needed.
    let k32_name = wide_z("kernel32.dll");
    let kernel32 = unsafe { GetModuleHandleW(k32_name.as_ptr()) };
    if kernel32.is_null() {
        return Err(format!(
            "GetModuleHandleW(kernel32.dll) failed: gle={}",
            unsafe { GetLastError() }
        ));
    }
    // NOTE: the local `GetProcAddress` extern above declares `lpProcName` as
    // `*const u8` (not `*const c_char`), so a byte-string literal with an
    // explicit trailing NUL is the correct pointer type without any cast.
    // A `c""` literal would give `*const c_char` and require a re-cast.
    #[allow(clippy::manual_c_str_literals)]
    let load_library_w = unsafe { GetProcAddress(kernel32, b"LoadLibraryW\0".as_ptr()) };
    if load_library_w.is_null() {
        return Err(format!(
            "GetProcAddress(LoadLibraryW) failed: gle={}",
            unsafe { GetLastError() }
        ));
    }

    let mut first_err: Option<String> = None;
    let mut any_loaded = false;
    for path_ascii in dll_paths {
        // LoadLibraryW wants UTF-16, but our payload stores DLL paths
        // as ASCII CStrings.  Re-encode to UTF-16 before WriteProcessMemory.
        let path_utf8 = match path_ascii.to_str() {
            Ok(s) => s,
            Err(_) => continue,
        };
        let path_wide = wide_z(path_utf8);
        let bytes = std::mem::size_of_val(path_wide.as_slice());

        let remote_addr = unsafe {
            VirtualAllocEx(
                process_handle,
                std::ptr::null_mut(),
                bytes,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_READWRITE,
            )
        };
        if remote_addr.is_null() {
            let gle = unsafe { GetLastError() };
            let msg = format!("VirtualAllocEx({bytes}) failed: gle={gle}");
            if first_err.is_none() {
                first_err = Some(msg);
            }
            continue;
        }

        let mut written: usize = 0;
        let ok = unsafe {
            WriteProcessMemory(
                process_handle,
                remote_addr,
                path_wide.as_ptr() as *const c_void,
                bytes,
                &mut written,
            )
        };
        if ok == 0 || written != bytes {
            let gle = unsafe { GetLastError() };
            unsafe { VirtualFreeEx(process_handle, remote_addr, 0, MEM_RELEASE) };
            let msg = format!("WriteProcessMemory failed: gle={gle} written={written}/{bytes}");
            if first_err.is_none() {
                first_err = Some(msg);
            }
            continue;
        }

        let thread = unsafe {
            CreateRemoteThread(
                process_handle,
                std::ptr::null(),
                0,
                load_library_w as *const c_void,
                remote_addr,
                0,
                std::ptr::null_mut(),
            )
        };
        if thread.is_null() {
            let gle = unsafe { GetLastError() };
            unsafe { VirtualFreeEx(process_handle, remote_addr, 0, MEM_RELEASE) };
            let msg = format!("CreateRemoteThread failed: gle={gle}");
            if first_err.is_none() {
                first_err = Some(msg);
            }
            continue;
        }

        // 30s budget: LoadLibraryW for our shim normally completes in
        // < 100 ms.  Anything beyond 30 s means the child is wedged on
        // the loader lock — better to abandon and let the resume
        // proceed unhooked than to hang the parent forever.
        let wait = unsafe { WaitForSingleObject(thread, 30_000) };
        let exit_code: u32 = if wait == WAIT_OBJECT_0 {
            let mut code: u32 = 0;
            let _ = unsafe { GetExitCodeThread(thread, &mut code) };
            code
        } else {
            0
        };
        unsafe { CloseHandle(thread) };
        unsafe { VirtualFreeEx(process_handle, remote_addr, 0, MEM_RELEASE) };

        if wait == WAIT_OBJECT_0 && exit_code != 0 {
            any_loaded = true;
        } else if wait == WAIT_TIMEOUT {
            if first_err.is_none() {
                first_err = Some("WaitForSingleObject timed out (loader lock?)".into());
            }
        } else if exit_code == 0 {
            // LoadLibraryW returns NULL (0) on failure.
            if first_err.is_none() {
                first_err = Some("LoadLibraryW in remote returned NULL".into());
            }
        }
    }

    if any_loaded {
        Ok(())
    } else {
        Err(first_err.unwrap_or_else(|| "no DLLs loaded".into()))
    }
}

/// Copy the parent shim DLL to a per-PID unique filename in TEMP so
/// the child's loader does not return the PEB-cached (already loaded
/// in parent → fork-copied) HMODULE.  Returns the unique-path CString
/// for `LoadLibraryW`, or `None` if the copy failed.
///
/// The per-PID name (`agentharborfs_interpose_shim_<pid>_<counter>.dll`)
/// gives each force-injected child its own DLL identity so the
/// fork-copied PEB entry (which references the original parent path)
/// doesn't collide with the LoadLibraryW lookup.
fn copy_dll_for_unique_load(parent_path: &CString, target_pid: u32) -> Option<CString> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);

    let src = parent_path.to_str().ok()?;
    let src_path = std::path::Path::new(src);
    if !src_path.exists() {
        return None;
    }
    let stem = src_path.file_stem()?.to_string_lossy().to_string();
    let ext = src_path
        .extension()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "dll".to_string());

    let temp_dir = std::env::temp_dir();
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let unique_name = format!("{stem}_fork_{target_pid}_{n}.{ext}");
    let dest = temp_dir.join(unique_name);

    if std::fs::copy(src_path, &dest).is_err() {
        return None;
    }
    CString::new(dest.to_string_lossy().into_owned()).ok()
}

/// Sibling-visible entry point for force-injecting into a child PID.
/// Called from `process_hooks` immediately after
/// `DetourCreateProcessWithDllsW` returns so Cygwin/MSYS forks have the
/// shim DLL even when entry-point injection is wiped by their
/// WriteProcessMemory fork-restore pass.  Idempotent per PID.
pub fn try_force_inject_pid(target_pid: u32) {
    try_force_inject(target_pid);
}

/// Force-load the shim DLL into a Cygwin/MSYS-forked child whose entry
/// point Detours' standard injection cannot reach.  Idempotent on `pid`.
fn try_force_inject(target_pid: u32) {
    let dll_paths = match super::process_hooks::payload_dlls_for_resume_inject() {
        Some(list) if !list.is_empty() => list,
        _ => return, // No payload — child propagation is disabled.
    };

    if !claim_pid(target_pid) {
        return; // Already attempted for this PID.
    }

    let process_handle = unsafe { OpenProcess(INJECT_ACCESS_RIGHTS, 0, target_pid) };
    if process_handle.is_null() {
        let gle = unsafe { GetLastError() };
        log_hook_str(
            "NtResumeThread",
            None,
            Some(&format!("pid={target_pid} OpenProcess gle={gle}")),
            "force-inject-skip",
            Outcome::Ok,
        );
        return;
    }

    // Skip if our DLL is already in the child's loader module list.
    // This avoids a redundant CreateRemoteThread for children that
    // Detours' entry-point injection DID reach (normal CreateProcessW
    // descendants of a hooked parent).
    if dll_already_loaded(process_handle, dll_paths) {
        unsafe { CloseHandle(process_handle) };
        return;
    }

    // Workaround for the Cygwin fork PEB-cache problem (see
    // load_libraries_remote doc-comment): copy each shim DLL to a
    // unique filename so the child's loader treats it as a fresh DLL
    // and actually runs DllMain.  Without this, the child's PEB
    // already lists the parent shim DLL — LoadLibraryW returns the
    // cached HMODULE without invoking our ctor, so no hooks attach.
    let unique_dll_paths: Vec<CString> = dll_paths
        .iter()
        .filter_map(|p| copy_dll_for_unique_load(p, target_pid))
        .collect();
    let effective: Vec<CString> = if unique_dll_paths.len() == dll_paths.len() {
        unique_dll_paths
    } else {
        // Fallback to original path if copy failed; better to attempt
        // injection on the original than skip entirely.
        dll_paths.to_vec()
    };
    let outcome = load_libraries_remote(process_handle, &effective);
    unsafe { CloseHandle(process_handle) };

    match outcome {
        Ok(()) => log_hook_str(
            "NtResumeThread",
            None,
            Some(&format!("pid={target_pid}")),
            "force-inject-ok",
            Outcome::Ok,
        ),
        Err(err) => log_hook_str(
            "NtResumeThread",
            None,
            Some(&format!("pid={target_pid} {err}")),
            "force-inject-fail",
            Outcome::Ok,
        ),
    }
}

// ─── Hook ─────────────────────────────────────────────────────────────────

/// Touch-point called from `windows::init()` so the resume-hook module's
/// `#[ctor::ctor]` registration symbol is reachable from live code and
/// the linker can't strip it as dead.  No-op at runtime.
pub fn touch_resume_hook_module() {}

// IMPORTANT (2026-06): empirical finding from bench-nim repro —
// neither `NtResumeThread`, `kernel32!ResumeThread`, nor
// `NtResumeProcess` ever fire when MSYS2 bash creates subshell
// children.  Cygwin's fork emulation creates the child WITHOUT
// `CREATE_SUSPENDED` (flags=0x428: CREATE_NEW_PROCESS_GROUP |
// DETACHED_PROCESS | CREATE_UNICODE_ENVIRONMENT — no 0x4) and never
// suspends/resumes the main thread externally.  Hooking those entry
// points to detect "child about to start, force-inject now" therefore
// doesn't help.  Documented in
// `memory/project_interpose_cygwin_fork_gap.md` so this dead-end
// isn't re-walked.
//
// The hook registration scaffolding (FFI declarations,
// `thread_owner_pid`, `try_force_inject`, `load_libraries_remote`,
// `call_init_remote`) is kept compiled because the same machinery is
// needed when a follow-up fix (SuspendThread-coordinated injection,
// per the resume_hook.rs module doc comment) is wired up.
