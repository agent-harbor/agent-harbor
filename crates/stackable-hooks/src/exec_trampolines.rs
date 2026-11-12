// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The exported names of the C library wrappers in `exec_wrappers.c`.
//!
//! Spec: `specs/Command-Execution-Tracing.md` § 8. A Rust `cdylib` exports
//! only the symbols Rust itself defines; C functions linked into it stay
//! local, so `exec_wrappers.c` keeps its implementations hidden and each
//! public name here is a naked function whose whole body is a tail jump to
//! one of them. A tail jump leaves the caller's argument registers and stack
//! exactly as they were — including, for the variadic `execl*`, the
//! arguments past the named ones and (x86-64) the vector-register count in
//! `%al` — so the C implementation sees the call as if it had been made to
//! it directly.
//!
//! Naked functions: <https://doc.rust-lang.org/reference/attributes/codegen.html#the-naked-attribute>.

macro_rules! trampolines {
    ($($export:ident => $target:ident),* $(,)?) => {
        $(
            #[unsafe(naked)]
            #[no_mangle]
            #[allow(non_snake_case)]
            pub unsafe extern "C" fn $export() {
                #[cfg(target_arch = "x86_64")]
                core::arch::naked_asm!("jmp {target}", target = sym $target);
                #[cfg(target_arch = "aarch64")]
                core::arch::naked_asm!("b {target}", target = sym $target);
            }
        )*
    };
}

// The C implementations (hidden in `exec_wrappers.c`). Declared once each:
// some are reached under more than one exported name.
extern "C" {
    fn stackable_hooks_execl();
    fn stackable_hooks_execle();
    fn stackable_hooks_execlp();
    fn stackable_hooks_system();
    fn stackable_hooks_popen();
    fn stackable_hooks_pclose();
    fn stackable_hooks_wordexp();
}

trampolines! {
    execl => stackable_hooks_execl,
    execle => stackable_hooks_execle,
    execlp => stackable_hooks_execlp,
    system => stackable_hooks_system,
    popen => stackable_hooks_popen,
    pclose => stackable_hooks_pclose,
    wordexp => stackable_hooks_wordexp,
    // Other exported names of the same functions: `_IO_popen` is a
    // default-versioned alias of `popen`, and `__libc_system`
    // (GLIBC_PRIVATE) is reachable through `dlsym`.
    _IO_popen => stackable_hooks_popen,
    __libc_system => stackable_hooks_system,
}
