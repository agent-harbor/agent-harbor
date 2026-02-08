// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![cfg(windows)]

use std::ffi::CString;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

static HOOK_COUNT: AtomicUsize = AtomicUsize::new(0);
static USE_CALL_REAL: AtomicBool = AtomicBool::new(false);

stackable_hooks::hook! {
    unsafe fn puts(s: *const libc::c_char) -> libc::c_int => test_hook_puts {
        HOOK_COUNT.fetch_add(1, Ordering::SeqCst);
        if USE_CALL_REAL.load(Ordering::SeqCst) {
            stackable_hooks::call_real!(puts, s)
        } else {
            stackable_hooks::call_next!(s)
        }
    }
}

fn call_puts(text: &str) {
    let c = CString::new(text).expect("cstring");
    unsafe {
        let _ = libc::puts(c.as_ptr());
    }
}

#[test]
fn windows_detours_hook_enable_disable_and_real_path() {
    stackable_hooks::enable_hooks();
    USE_CALL_REAL.store(false, Ordering::SeqCst);
    HOOK_COUNT.store(0, Ordering::SeqCst);

    call_puts("stackable-hooks-test-next");
    assert_eq!(HOOK_COUNT.load(Ordering::SeqCst), 1);

    stackable_hooks::disable_hooks();
    call_puts("stackable-hooks-test-disabled");
    assert_eq!(HOOK_COUNT.load(Ordering::SeqCst), 1);

    stackable_hooks::enable_hooks();
    USE_CALL_REAL.store(true, Ordering::SeqCst);
    call_puts("stackable-hooks-test-real");
    assert_eq!(HOOK_COUNT.load(Ordering::SeqCst), 2);
}
