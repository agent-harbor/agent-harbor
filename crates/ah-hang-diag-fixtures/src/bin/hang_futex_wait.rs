// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fixture: Futex wait that never wakes.
//!
//! This fixture uses the Linux futex syscall directly to enter a wait state
//! that will never be woken up. This is a low-level synchronization primitive
//! that underlies most mutex implementations on Linux.
//!
//! # Expected Classification
//!
//! This fixture should be classified as `BlockedCategory::DeadlockOrContention`
//! or `BlockedCategory::ResourceWait`.
//!
//! # Indicators
//!
//! - Process state: `S` (interruptible sleep)
//! - Syscall: `futex` with FUTEX_WAIT operation
//! - wchan: `futex_wait_queue`
//!
//! # Platform Support
//!
//! This fixture only works on Linux. On other platforms, it signals ready
//! and exits immediately with an informative message.

use ah_hang_diag_fixtures::signal_ready;

#[cfg(target_os = "linux")]
fn main() {
    use std::sync::atomic::{AtomicU32, Ordering};

    // The futex word that we'll wait on
    // We use an AtomicU32 because futex operates on 32-bit words
    static FUTEX_WORD: AtomicU32 = AtomicU32::new(0);

    // Signal that we're about to enter futex wait
    signal_ready();

    // Call futex(FUTEX_WAIT) to wait on the futex word
    // This will block forever because nothing will wake it up
    //
    // FUTEX_WAIT: If the value at *uaddr equals val, sleep until FUTEX_WAKE
    // We set val to 0, which matches FUTEX_WORD, so we will wait
    //
    // SAFETY: We're calling futex with a valid pointer to our static AtomicU32
    unsafe {
        let ptr = FUTEX_WORD.as_ptr();
        let val = FUTEX_WORD.load(Ordering::SeqCst);

        // futex(uaddr, FUTEX_WAIT, val, timeout, uaddr2, val3)
        // FUTEX_WAIT = 0
        // timeout = null (wait forever)
        libc::syscall(
            libc::SYS_futex,
            ptr,
            libc::FUTEX_WAIT,
            val,
            std::ptr::null::<libc::timespec>(),
            std::ptr::null::<u32>(),
            0u32,
        );
    }

    // We should never reach here, but if we do, exit cleanly
    std::process::exit(0);
}

#[cfg(not(target_os = "linux"))]
fn main() {
    use std::io::Write;

    // On non-Linux platforms, signal ready and exit with an explanation
    signal_ready();

    // Write to stderr without using eprintln! macro
    let _ = std::io::stderr().write_all(b"hang_futex_wait: This fixture only works on Linux\n");
    let _ = std::io::stderr()
        .write_all(b"On this platform, the fixture exits immediately after signaling ready\n");

    // Exit with a special code to indicate "not applicable"
    std::process::exit(0);
}
