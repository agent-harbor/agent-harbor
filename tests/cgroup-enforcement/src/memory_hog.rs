// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Memory hog program to test memory limit enforcement
//! This program tries to allocate as much memory as possible
//! to trigger cgroup memory limits and OOM kills.
//!
//! SAFETY: This program only performs the memory attack when run inside
//! the sandbox with the SANDBOX_TEST_MODE environment variable set.

use cgroup_enforcement_tests::{
    HELPER_ERROR_EXIT_CODE, MEMORY_HOG_CEILING_ENV, MEMORY_HOG_HARD_CEILING_BYTES,
    SAFETY_CEILING_EXIT_CODE, downward_only_ceiling,
};
use std::alloc::{Layout, alloc};
use tracing::{debug, error, info, warn};

const SANDBOX_TEST_ENV: &str = "SANDBOX_TEST_MODE";

fn main() {
    // Initialize tracing
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        let _ = tracing_subscriber::fmt::try_init();
    });

    // Safety check: only run the attack if we're in a sandboxed test environment
    if std::env::var(SANDBOX_TEST_ENV).is_err() {
        warn!("safety: memory_hog should only be run inside the sandbox for testing");
        warn!(
            env = SANDBOX_TEST_ENV,
            "set environment variable to enable the attack"
        );
        warn!("this prevents accidental system memory exhaustion during development");
        std::process::exit(1);
    }

    let safety_ceiling =
        match downward_only_ceiling(MEMORY_HOG_CEILING_ENV, MEMORY_HOG_HARD_CEILING_BYTES) {
            Ok(ceiling) => ceiling,
            Err(message) => {
                error!(%message, "invalid memory hog safety configuration");
                std::process::exit(HELPER_ERROR_EXIT_CODE);
            }
        };

    info!(
        safety_ceiling_bytes = safety_ceiling,
        "running in sandbox test mode - proceeding with bounded memory pressure"
    );

    let mut allocations = Vec::new();
    let mut total_allocated = 0u64;
    const ALLOCATION_CHUNK_BYTES: usize = 1024 * 1024;
    // SAFETY: `sysconf` has no pointer arguments and only queries an immutable
    // process attribute.
    let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    if page_size <= 0 {
        error!("failed to determine the host page size");
        std::process::exit(HELPER_ERROR_EXIT_CODE);
    }
    let page_size = usize::try_from(page_size).unwrap_or(ALLOCATION_CHUNK_BYTES);

    while total_allocated < safety_ceiling {
        let allocation_size =
            usize::try_from((safety_ceiling - total_allocated).min(ALLOCATION_CHUNK_BYTES as u64))
                .unwrap_or(ALLOCATION_CHUNK_BYTES);
        unsafe {
            let layout = match Layout::from_size_align(allocation_size, 8) {
                Ok(layout) => layout,
                Err(layout_error) => {
                    error!(%layout_error, allocation_size, "invalid memory allocation layout");
                    std::process::exit(HELPER_ERROR_EXIT_CODE);
                }
            };
            let ptr = alloc(layout);

            if ptr.is_null() {
                error!(
                    total_allocated_bytes = total_allocated,
                    allocation_size,
                    "bounded allocation failed; only a cgroup OOM event may prove enforcement"
                );
                std::process::exit(HELPER_ERROR_EXIT_CODE);
            }

            // Fault every page into this process and make the writes
            // observable to the compiler. A bulk memset whose contents are
            // never read can be eliminated, which would test virtual address
            // allocation rather than cgroup-accounted resident memory.
            for offset in (0..allocation_size).step_by(page_size) {
                ptr.add(offset).write_volatile(0xAA);
            }

            allocations.push((ptr, layout));
            total_allocated += allocation_size as u64;

            if allocations.len() % 10 == 0 {
                debug!(
                    chunks = allocations.len(),
                    total_mb = total_allocated / (1024 * 1024),
                    "allocation progress"
                );
            }
        }
    }

    error!(
        safety_ceiling_bytes = safety_ceiling,
        allocated_bytes = total_allocated,
        chunks = allocations.len(),
        "MEMORY_HOG_SAFETY_CEILING_REACHED: configured cgroup did not stop the helper"
    );
    std::process::exit(SAFETY_CEILING_EXIT_CODE);
}
