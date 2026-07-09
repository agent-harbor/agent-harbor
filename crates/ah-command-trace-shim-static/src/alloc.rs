// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Minimal bump allocator backed by a single anonymous `mmap` arena.
//!
//! The injected static shim cannot call the target's `malloc` (there may be no
//! libc, and even where there is one, calling into the very allocator we may be
//! interposing is unsafe during a ctor). Instead it carves allocations out of a
//! fixed arena obtained with a raw `mmap` syscall and never frees (bump/arena
//! semantics). This is sufficient for the M1 substrate (path buffers, maps
//! parsing scratch); a real free-list can come later without changing callers.

use crate::raw_syscall::{
    sys_mmap, MAP_ANONYMOUS, MAP_FAILED, MAP_PRIVATE, PROT_READ, PROT_WRITE,
};
use core::sync::atomic::{AtomicUsize, Ordering};

/// Default arena size: 1 MiB. Ample for the M1 substrate's transient buffers.
pub const ARENA_SIZE: usize = 1 << 20;

pub struct BumpArena {
    /// Base address of the mmap'd region, or 0 if not yet initialised.
    base: AtomicUsize,
    /// Next free offset within the arena.
    offset: AtomicUsize,
    /// Total capacity of the arena.
    capacity: AtomicUsize,
}

impl BumpArena {
    pub const fn new() -> Self {
        BumpArena {
            base: AtomicUsize::new(0),
            offset: AtomicUsize::new(0),
            capacity: AtomicUsize::new(0),
        }
    }

    /// Map the backing arena. Idempotent: a second call is a no-op if already
    /// mapped. Returns false if the mmap failed.
    pub fn init(&self, size: usize) -> bool {
        if self.base.load(Ordering::Acquire) != 0 {
            return true;
        }
        let ret = unsafe {
            sys_mmap(
                0,
                size,
                PROT_READ | PROT_WRITE,
                MAP_PRIVATE | MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        if ret == MAP_FAILED || ret <= 0 {
            return false;
        }
        // Publish capacity/offset before base so any reader that sees a
        // non-zero base also sees a valid capacity.
        self.capacity.store(size, Ordering::Release);
        self.offset.store(0, Ordering::Release);
        self.base.store(ret as usize, Ordering::Release);
        true
    }

    /// Allocate `len` bytes with the given power-of-two `align`.
    /// Returns a null pointer on exhaustion or if the arena is uninitialised.
    pub fn alloc(&self, len: usize, align: usize) -> *mut u8 {
        let base = self.base.load(Ordering::Acquire);
        if base == 0 {
            return core::ptr::null_mut();
        }
        let cap = self.capacity.load(Ordering::Acquire);
        let align = align.max(1);
        loop {
            let cur = self.offset.load(Ordering::Acquire);
            // Align the current cursor up.
            let aligned = (cur + align - 1) & !(align - 1);
            let end = match aligned.checked_add(len) {
                Some(e) => e,
                None => return core::ptr::null_mut(),
            };
            if end > cap {
                return core::ptr::null_mut();
            }
            if self
                .offset
                .compare_exchange(cur, end, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return (base + aligned) as *mut u8;
            }
            // Lost the race; retry.
        }
    }

    /// Bytes used so far (for diagnostics/tests; consumed by SBI-M2+).
    #[allow(dead_code)]
    pub fn used(&self) -> usize {
        self.offset.load(Ordering::Acquire)
    }
}

/// Process-wide arena for the substrate.
pub static GLOBAL_ARENA: BumpArena = BumpArena::new();

/// Ensure the global arena is mapped. Safe to call repeatedly.
pub fn ensure_global_arena() -> bool {
    GLOBAL_ARENA.init(ARENA_SIZE)
}
