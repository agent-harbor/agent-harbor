// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Whether the recording hooks must make no syscall of their own.
//!
//! A process under a seccomp filter may be killed for any syscall it did not
//! list, `getpid` included, and asking whether a filter is installed is such a
//! syscall too. So the shim keeps the answer in memory, and every recording
//! hook reads it before anything else. It is set where the shim learns of the
//! filter: at load for an image known by its name, and in the `prctl` hook
//! just before the filter is installed.
//!
//! It covers recording only. The exec veto ([`crate::exec_veto`]) never reads
//! it: a filter does not lift a refusal.
//! @spec specs/Command-Execution-Tracing.md § "10. Images that run under a seccomp filter (Linux)"

use std::sync::atomic::{AtomicU32, Ordering};

/// How many reasons for silence hold. A count, not a flag: a filter the
/// kernel refuses takes back its own reason only, never another thread's.
static REASONS: AtomicU32 = AtomicU32::new(0);

/// Whether the recording hooks must stay out of the way. One atomic load.
pub(crate) fn is_silent() -> bool {
    REASONS.load(Ordering::Acquire) != 0
}

/// Be silent from now on, in this process and the children it forks. An exec
/// ends it: the new image loads its own copy of the shim.
#[cfg(target_os = "linux")]
pub(crate) fn begin() {
    REASONS.fetch_add(1, Ordering::AcqRel);
}

/// Take back one [`begin`]: the filter it announced was not installed.
#[cfg(target_os = "linux")]
pub(crate) fn take_back() {
    REASONS.fetch_sub(1, Ordering::AcqRel);
}
