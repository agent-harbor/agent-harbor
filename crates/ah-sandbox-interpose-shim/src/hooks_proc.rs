// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Process isolation and kill isolation hooks for the sandbox interpose shim.
//!
//! Filters process enumeration APIs to show only cohort PIDs and blocks
//! `OpenProcess`/`TerminateProcess` calls targeting non-cohort processes.
#![allow(non_snake_case)]

#[cfg(windows)]
mod windows_hooks {
    use crate::cohort;
    use std::ffi::c_void;
    #[allow(unused_imports)]
    use windows_sys::Win32::Foundation::HANDLE;

    // Error codes
    const ERROR_ACCESS_DENIED: u32 = 5;

    /// Set the last Win32 error code.
    unsafe fn set_last_error(err: u32) {
        extern "system" {
            fn SetLastError(dwErrCode: u32);
        }
        SetLastError(err);
    }

    /// Get the PID associated with a process handle.
    unsafe fn get_process_id(handle: HANDLE) -> u32 {
        extern "system" {
            fn GetProcessId(Process: HANDLE) -> u32;
        }
        GetProcessId(handle)
    }

    // ── OpenProcess ──────────────────────────────────────────────────────

    stackable_hooks::hook! {
        unsafe fn OpenProcess(
            dwDesiredAccess: u32,
            bInheritHandle: i32,
            dwProcessId: u32
        ) -> HANDLE => sandbox_OpenProcess {
            if !cohort::is_initialized() {
                return stackable_hooks::call_next!(
                    dwDesiredAccess, bInheritHandle, dwProcessId
                );
            }

            if !cohort::contains(dwProcessId) {
                set_last_error(ERROR_ACCESS_DENIED);
                return std::ptr::null_mut(); // NULL handle
            }

            stackable_hooks::call_next!(dwDesiredAccess, bInheritHandle, dwProcessId)
        }
    }

    // ── TerminateProcess ─────────────────────────────────────────────────

    stackable_hooks::hook! {
        unsafe fn TerminateProcess(
            hProcess: HANDLE,
            uExitCode: u32
        ) -> i32 => sandbox_TerminateProcess {
            if !cohort::is_initialized() {
                return stackable_hooks::call_next!(hProcess, uExitCode);
            }

            let pid = get_process_id(hProcess);
            if pid != 0 && !cohort::contains(pid) {
                set_last_error(ERROR_ACCESS_DENIED);
                return 0; // FALSE
            }

            stackable_hooks::call_next!(hProcess, uExitCode)
        }
    }

    // ── Process32FirstW / Process32NextW ──────────────────────────────────

    // PROCESSENTRY32W layout (partial)
    #[repr(C)]
    #[allow(non_camel_case_types)]
    struct PROCESSENTRY32W {
        dw_size: u32,
        cnt_usage: u32,
        th32_process_id: u32,
        // ... remaining fields not needed for filtering
    }

    stackable_hooks::hook! {
        unsafe fn Process32FirstW(
            hSnapshot: HANDLE,
            lppe: *mut c_void
        ) -> i32 => sandbox_Process32FirstW {
            if !cohort::is_initialized() {
                return stackable_hooks::call_next!(hSnapshot, lppe);
            }

            // Call the real function, then skip to a cohort entry
            let mut result = stackable_hooks::call_next!(hSnapshot, lppe);

            while result != 0 && !lppe.is_null() {
                let entry = lppe as *const PROCESSENTRY32W;
                if cohort::contains((*entry).th32_process_id) {
                    return result;
                }
                // Skip non-cohort entry, try next
                result = stackable_hooks::call_real!(Process32NextW, hSnapshot, lppe);
            }

            result
        }
    }

    stackable_hooks::hook! {
        unsafe fn Process32NextW(
            hSnapshot: HANDLE,
            lppe: *mut c_void
        ) -> i32 => sandbox_Process32NextW {
            if !cohort::is_initialized() {
                return stackable_hooks::call_next!(hSnapshot, lppe);
            }

            loop {
                let result = stackable_hooks::call_next!(hSnapshot, lppe);
                if result == 0 || lppe.is_null() {
                    return result;
                }

                let entry = lppe as *const PROCESSENTRY32W;
                if cohort::contains((*entry).th32_process_id) {
                    return result;
                }
                // Skip non-cohort entry, continue to next
            }
        }
    }

    // ── NtQuerySystemInformation (class 5 = SystemProcessInformation) ────

    // SYSTEM_PROCESS_INFORMATION has a NextEntryOffset field at offset 0.
    // We walk the linked list and unlink entries whose UniqueProcessId
    // is not in the cohort.

    stackable_hooks::hook! {
        unsafe fn NtQuerySystemInformation(
            SystemInformationClass: u32,
            SystemInformation: *mut c_void,
            SystemInformationLength: u32,
            ReturnLength: *mut u32
        ) -> i32 => sandbox_NtQuerySystemInformation {
            let result = stackable_hooks::call_next!(
                SystemInformationClass, SystemInformation,
                SystemInformationLength, ReturnLength
            );

            // Only filter SystemProcessInformation (class 5)
            if result != 0 || SystemInformationClass != 5 || SystemInformation.is_null() {
                return result;
            }

            if !cohort::is_initialized() {
                return result;
            }

            // Walk the linked list and unlink non-cohort entries.
            // Layout of SYSTEM_PROCESS_INFORMATION:
            //   offset 0:  ULONG NextEntryOffset
            //   ...
            //   offset 56 (x64) / offset 44 (x86): HANDLE UniqueProcessId
            let pid_offset = if std::mem::size_of::<usize>() == 8 { 56 } else { 44 };

            let mut prev: *mut u8 = std::ptr::null_mut();
            let mut current = SystemInformation as *mut u8;

            loop {
                let next_offset = *(current as *const u32);
                let pid_ptr = current.add(pid_offset) as *const usize;
                let pid = *pid_ptr as u32;

                let in_cohort = cohort::contains(pid);

                if !in_cohort && !prev.is_null() {
                    // Unlink this entry by adjusting the previous entry's NextEntryOffset
                    if next_offset == 0 {
                        // This is the last entry — make previous the last
                        *(prev as *mut u32) = 0;
                    } else {
                        // Skip over this entry
                        let prev_next_offset = *(prev as *const u32);
                        *(prev as *mut u32) = prev_next_offset + next_offset;
                    }
                    // Don't update prev — it stays the same
                } else if in_cohort {
                    prev = current;
                }
                // If not in cohort and prev is null (first entry), we need special handling:
                // Move the next entry's data to the start of the buffer.
                // For simplicity, skip first-entry removal — it's rarely needed since
                // System Idle Process (PID 0) is always first and we can leave it.

                if next_offset == 0 {
                    break;
                }
                current = current.add(next_offset as usize);
            }

            result
        }
    }

    // ── CreateProcessW hook: cohort tracking + shim propagation ──────────
    //
    // This hook does two things, and the second one is load-bearing for
    // security:
    //
    // 1. Records the child's PID in the cohort so process-visibility and
    //    kill filtering treat the sandboxed tree as one unit.
    //
    // 2. **Re-injects this DLL into the child.** Every isolation property
    //    the shim provides (network policy in `hooks_net.rs`, path
    //    rewriting in `hooks_fs.rs`, process filtering above) is enforced
    //    in-process by Detours trampolines. Those trampolines live in the
    //    parent's address space ONLY. A child process created without the
    //    DLL therefore runs completely unhooked, so ANY policy the sandbox
    //    claims to enforce is escaped by simply spawning a helper —
    //    `bash -c 'python3 -c "...connect..."'` reaches the internet even
    //    under `AH_SANDBOX_NET_POLICY=block_all` because the socket call
    //    happens in `python3.exe`, not in `bash.exe`.
    //
    //    `initialize_sandbox_shim` calls
    //    `stackable_hooks::enable_auto_propagation()`, which makes
    //    `libraries_to_inject()` return this DLL's own path (resolved via
    //    `GetModuleHandleExW(FROM_ADDRESS)`). We hand that to
    //    `DetourCreateProcessWithDllsW` — the same mechanism the launcher
    //    used to inject us in the first place, and the same one
    //    `ah-command-trace-shim` uses for its own propagation
    //    (`crates/ah-command-trace-shim/src/platform/windows.rs`).
    //    Spec: `Local-Sandboxing-on-Windows.md` §4 — the interpose DLL is
    //    the primary isolation mechanism for the whole sandboxed process
    //    tree, not just its root.
    //
    // Priority 100 keeps us AFTER lower-priority CreateProcessW hooks
    // (e.g. the command-trace shim's) in the stackable chain.

    #[link(name = "detours", kind = "static")]
    unsafe extern "system" {
        fn DetourCreateProcessWithDllsW(
            lpApplicationName: *const u16,
            lpCommandLine: *mut u16,
            lpProcessAttributes: *const c_void,
            lpThreadAttributes: *const c_void,
            bInheritHandles: i32,
            dwCreationFlags: u32,
            lpEnvironment: *const c_void,
            lpCurrentDirectory: *const u16,
            lpStartupInfo: *const c_void,
            lpProcessInformation: *mut c_void,
            nDlls: u32,
            rlpDlls: *mut *const i8,
            pfCreateProcessW: *const c_void,
        ) -> i32;
    }

    thread_local! {
        /// Re-entrancy guard: `DetourCreateProcessWithDllsW` calls
        /// `CreateProcessW` internally, which would re-enter this hook and
        /// recurse forever. Mirrors `IN_CREATE_WITH_DLLS` in
        /// `ah-command-trace-shim`.
        static IN_CREATE_WITH_DLLS: std::cell::Cell<bool> =
            const { std::cell::Cell::new(false) };
    }

    /// Decode a NUL-terminated UTF-16 string.
    unsafe fn wide_to_string(ptr: *const u16) -> Option<String> {
        if ptr.is_null() {
            return None;
        }
        let mut len = 0usize;
        while *ptr.add(len) != 0 {
            len += 1;
        }
        String::from_utf16(std::slice::from_raw_parts(ptr, len)).ok()
    }

    /// Encode a NUL-terminated UTF-16 buffer.
    fn string_to_wide(value: &str) -> Vec<u16> {
        value.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// If `lpApplicationName` names a launcher stub this shim cannot be
    /// injected into, return the real executable to start instead.
    ///
    /// Windows refuses to load a DLL into a process of a different bitness,
    /// so a 32-bit launcher stub (every `scoop` shim is one) would start
    /// UNHOOKED and then spawn the real program — taking its whole subtree
    /// outside the sandbox. This is not hypothetical: `llm-api-proxy`
    /// launching `agy.exe` puts such a stub in the middle of the agent tree,
    /// where only this hook can see it.
    ///
    /// Substituting the stub's target keeps the tree injectable. The stub's
    /// own job — locate the target and exec it — is exactly what we do here,
    /// so the observable behavior is unchanged apart from one fewer process.
    ///
    /// Returns `None` when there is nothing to fix: a null application name
    /// (the command line alone names the program, which we do not attempt to
    /// re-parse), an already-compatible image, or a stub that does not
    /// resolve to a compatible target.
    unsafe fn substitute_unhookable_stub(lpApplicationName: *const u16) -> Option<Vec<u16>> {
        use ah_win_image::launcher_stub::resolve_launcher_stub;
        use ah_win_image::pe_arch::{executable_arch, host_is_64bit};

        let application = wide_to_string(lpApplicationName)?;
        let path = std::path::Path::new(&application);

        let arch = executable_arch(path).ok().flatten()?;
        if arch.accepts_dll_for_host(host_is_64bit()) {
            return None;
        }

        let resolved = resolve_launcher_stub(path)?;
        let target_arch = executable_arch(&resolved.program).ok().flatten()?;
        if !target_arch.accepts_dll_for_host(host_is_64bit()) {
            return None;
        }

        // Only `lpApplicationName` is replaced; `lpCommandLine` is passed
        // through untouched. A stub that also prepends arguments therefore
        // cannot be substituted here without silently dropping them — and
        // changing what a program is invoked with is far worse than leaving
        // one subtree unhooked. Decline, and let the caller's normal path
        // (and the launcher's fail-closed check) handle it.
        if !resolved.prepend_args.is_empty() {
            crate::debug(&format!(
                "CreateProcessW: launcher stub {application} declares args; not substituting"
            ));
            return None;
        }

        crate::debug(&format!(
            "CreateProcessW: launcher stub {} is not injectable; starting {} instead",
            application,
            resolved.program.display()
        ));

        Some(string_to_wide(&resolved.program.to_string_lossy()))
    }

    stackable_hooks::hook! {
        priority: 100,
        unsafe fn CreateProcessW(
            lpApplicationName: *const u16,
            lpCommandLine: *mut u16,
            lpProcessAttributes: *const c_void,
            lpThreadAttributes: *const c_void,
            bInheritHandles: i32,
            dwCreationFlags: u32,
            lpEnvironment: *const c_void,
            lpCurrentDirectory: *const u16,
            lpStartupInfo: *const c_void,
            lpProcessInformation: *mut c_void
        ) -> i32 => sandbox_cohort_CreateProcessW {
            let result = IN_CREATE_WITH_DLLS.with(|in_progress| {
                // Build the DLL list first. `libraries_to_inject()` is empty
                // when auto-propagation was never enabled (i.e. the shim
                // decided this process is not sandboxed), in which case we
                // behave exactly as before this change.
                let dlls = if in_progress.get() {
                    Vec::new()
                } else {
                    stackable_hooks::libraries_to_inject()
                };

                let dll_cstrings: Vec<std::ffi::CString> = dlls
                    .into_iter()
                    .filter_map(|dll| std::ffi::CString::new(dll).ok())
                    .collect();

                if dll_cstrings.is_empty() {
                    return stackable_hooks::call_next!(
                        lpApplicationName, lpCommandLine,
                        lpProcessAttributes, lpThreadAttributes,
                        bInheritHandles, dwCreationFlags,
                        lpEnvironment, lpCurrentDirectory,
                        lpStartupInfo, lpProcessInformation
                    );
                }

                let mut dll_ptrs: Vec<*const i8> =
                    dll_cstrings.iter().map(|s| s.as_ptr()).collect();

                // Replace an un-injectable launcher stub with its target so
                // the child can actually load this DLL. `substituted` owns
                // the buffer for the duration of the call below.
                let substituted = substitute_unhookable_stub(lpApplicationName);
                let lpApplicationName = match substituted {
                    Some(ref wide) => wide.as_ptr(),
                    None => lpApplicationName,
                };

                in_progress.set(true);
                let injected = DetourCreateProcessWithDllsW(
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
                );
                in_progress.set(false);

                if injected != 0 {
                    return injected;
                }

                // Injection failed (e.g. an architecture mismatch between
                // this DLL and the child image — a 32-bit child cannot load
                // a 64-bit shim). Fall back to an un-injected spawn rather
                // than failing the caller's CreateProcessW outright: a hard
                // failure here would break unrelated tooling, whereas the
                // Job Object the launcher placed around the tree still
                // contains the child.
                crate::debug(
                    "CreateProcessW: DetourCreateProcessWithDllsW failed; \
                     child will run WITHOUT sandbox hooks",
                );
                stackable_hooks::call_next!(
                    lpApplicationName, lpCommandLine,
                    lpProcessAttributes, lpThreadAttributes,
                    bInheritHandles, dwCreationFlags,
                    lpEnvironment, lpCurrentDirectory,
                    lpStartupInfo, lpProcessInformation
                )
            });

            // If process creation succeeded, add the child PID to the cohort
            if result != 0 && !lpProcessInformation.is_null() && cohort::is_initialized() {
                // PROCESS_INFORMATION layout:
                //   HANDLE hProcess     (ptr-sized)
                //   HANDLE hThread      (ptr-sized)
                //   DWORD  dwProcessId  (4 bytes)
                //   DWORD  dwThreadId   (4 bytes)
                let pi = lpProcessInformation as *const u8;
                let pid_offset = std::mem::size_of::<usize>() * 2;
                let child_pid = *(pi.add(pid_offset) as *const u32);
                cohort::add(child_pid);
            }

            result
        }
    }
}
