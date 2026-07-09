// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Minimal futex-based mutex (no `pthread`, no libc).
//!
//! Three-state futex lock (Drepper's "Futexes Are Tricky"): 0 = unlocked,
//! 1 = locked/no waiters, 2 = locked/maybe waiters. The static shim needs a
//! cheap sync primitive for its resident global state (e.g. the maps cache);
//! this is the minimal real implementation, not a stub. The `FUTEX_PRIVATE`
//! flag keeps the futex process-private, matching the injected-runtime model.

use crate::raw_syscall::{sys_futex, FUTEX_PRIVATE_FLAG, FUTEX_WAIT, FUTEX_WAKE};
use core::sync::atomic::{AtomicU32, Ordering};

pub struct FutexMutex {
    state: AtomicU32,
}

impl FutexMutex {
    pub const fn new() -> Self {
        FutexMutex {
            state: AtomicU32::new(0),
        }
    }

    pub fn lock(&self) {
        // Fast path: 0 -> 1.
        if self
            .state
            .compare_exchange(0, 1, Ordering::Acquire, Ordering::Relaxed)
            .is_ok()
        {
            return;
        }
        // Contended path: transition to 2 (maybe-waiters) and park.
        loop {
            // If it was already 2, or we can bump it to 2, wait.
            if self.state.swap(2, Ordering::Acquire) == 0 {
                return;
            }
            unsafe {
                sys_futex(
                    self.state.as_ptr() as *const u32,
                    FUTEX_WAIT | FUTEX_PRIVATE_FLAG,
                    2,
                );
            }
        }
    }

    pub fn unlock(&self) {
        // If there were possible waiters, wake one.
        if self.state.swap(0, Ordering::Release) == 2 {
            unsafe {
                sys_futex(
                    self.state.as_ptr() as *const u32,
                    FUTEX_WAKE | FUTEX_PRIVATE_FLAG,
                    1,
                );
            }
        }
    }
}

/// RAII guard.
pub struct FutexGuard<'a> {
    m: &'a FutexMutex,
}

impl FutexMutex {
    pub fn guard(&self) -> FutexGuard<'_> {
        self.lock();
        FutexGuard { m: self }
    }
}

impl Drop for FutexGuard<'_> {
    fn drop(&mut self) {
        self.m.unlock();
    }
}
