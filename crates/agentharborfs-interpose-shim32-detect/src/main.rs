// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! 32-bit address-detection helper for cross-bitness DLL injection.
//!
//! When the 64-bit AgentHarborFS interpose shim needs to inject into a
//! 32-bit (WOW64) child, the standard Detours fast path silently
//! fails because the parent's resolved `LoadLibraryA` and
//! `GetProcAddress` addresses are 64-bit and the child's
//! `kernel32.dll` is the 32-bit (SysWOW64) variant at a different
//! base address.  This tiny program — itself compiled as 32-bit —
//! prints those two addresses as they appear in 32-bit kernel32, so
//! the 64-bit parent can build a 32-bit assembly stub that
//! `LoadLibraryA`s the 32-bit shim DLL inside the child.
//!
//! Pattern lifted verbatim from `gittup/tup`'s `tup32detect.exe`:
//!   https://github.com/gittup/tup/blob/master/src/dllinject/dllinject.c
//!
//! The 64-bit parent calls us via `CreateProcess` with a captured
//! stdout pipe, reads our one line of output, and `sscanf`s it back
//! as `"%x-%x\n"`.  Build target: `i686-pc-windows-msvc`.
//!
//! ## Output format (stable contract)
//!
//! Single line: `<LoadLibraryA_hex>-<GetProcAddress_hex>\n`
//!
//! Both values are 32-bit addresses formatted as lowercase
//! hexadecimal with NO `0x` prefix and NO leading zeros.  Matches
//! `sscanf "%x-%x"` exactly.  Any change to this format is a
//! breaking change to the parent's parser.
//!
//! ## Why a separate binary
//!
//! Windows lets 32-bit code call into the 64-bit kernel32 export
//! table only via WOW64 thunks — but the export ADDRESSES we hand
//! to a 32-bit `LoadLibraryA` stub in a 32-bit child must be 32-bit
//! and resolved in the 32-bit kernel32 namespace.  The cleanest way
//! to get those addresses is to run a 32-bit program and let the
//! OS resolve `&LoadLibraryA` for us.

#![cfg_attr(not(target_os = "windows"), allow(unused))]

#[cfg(target_os = "windows")]
fn main() {
    use std::io::Write;
    use std::os::raw::c_void;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleW(lpModuleName: *const u16) -> *mut c_void;
        fn GetProcAddress(hModule: *mut c_void, lpProcName: *const u8) -> *mut c_void;
    }

    let wide: Vec<u16> = "kernel32.dll\0".encode_utf16().collect();
    let kernel32 = unsafe { GetModuleHandleW(wide.as_ptr()) };
    if kernel32.is_null() {
        let _ = writeln!(
            std::io::stderr(),
            "agentharborfs-interpose-shim32-detect: GetModuleHandleW(kernel32.dll) failed"
        );
        std::process::exit(1);
    }

    // The local `GetProcAddress` extern above declares `lpProcName` as
    // `*const u8` (matching `windows-sys`'s `PCSTR = *const u8`). A byte
    // string with an explicit trailing NUL is the correct pointer type
    // without any cast. A `c""` literal would give `*const c_char` and
    // require an extra cast.
    #[allow(clippy::manual_c_str_literals)]
    let load_lib_a = unsafe { GetProcAddress(kernel32, b"LoadLibraryA\0".as_ptr()) };
    #[allow(clippy::manual_c_str_literals)]
    let get_proc_addr = unsafe { GetProcAddress(kernel32, b"GetProcAddress\0".as_ptr()) };
    if load_lib_a.is_null() || get_proc_addr.is_null() {
        let _ = writeln!(
            std::io::stderr(),
            "agentharborfs-interpose-shim32-detect: GetProcAddress failed: load_lib_a={:?} get_proc_addr={:?}",
            load_lib_a,
            get_proc_addr
        );
        std::process::exit(1);
    }

    // On 32-bit Windows, pointers are 32-bit.  The cast captures
    // exactly the address layout that the 32-bit child's loader
    // sees.  Lowercase hex, no `0x` prefix — matches the parent's
    // `sscanf "%x-%x"` exactly.
    let _ = writeln!(
        std::io::stdout(),
        "{:x}-{:x}",
        load_lib_a as usize,
        get_proc_addr as usize
    );
}

#[cfg(not(target_os = "windows"))]
// This binary's only purpose is the Windows side (probing the 32-bit
// shim path); the cfg-not-windows fallback exists so `cargo check` on
// other platforms doesn't break, and it's never run in production —
// using `eprintln!` here is fine.
#[allow(clippy::disallowed_methods)]
fn main() {
    use std::io::Write;
    let _ = writeln!(
        std::io::stderr(),
        "agentharborfs-interpose-shim32-detect is Windows-only"
    );
    std::process::exit(1);
}
