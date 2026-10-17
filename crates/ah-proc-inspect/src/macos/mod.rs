// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! macOS process inspection via `libproc` (anti-halting status M2).
//!
//! This module provides [`MacosProcessInspector`], the macOS implementation
//! of [`ProcessInspector`](crate::ProcessInspector), and — in
//! [`libproc`] — the richer macOS-specific reads the hang classifier needs:
//! task CPU and syscall counters, per-thread Mach run states and CPU times,
//! and the descriptor inventory including TCP states and pipe buffers.
//!
//! Everything works **without** the debugger entitlement: the reads are the
//! `proc_pidinfo` / `proc_pidfdinfo` flavours XNU serves to any process of
//! the caller's effective uid (`specs/Agent-Anti-Halting.md` § "macOS
//! Degraded Mode"). What needs `task_for_pid` — the current system call,
//! register state, stacks — is not attempted here; stacks are the hang
//! classifier's L2 business (`sample(1)`).
//!
//! # References
//!
//! - `<sys/proc_info.h>`: <https://github.com/apple-oss-distributions/xnu/blob/main/bsd/sys/proc_info.h>
//! - XNU `proc_info.c`: <https://github.com/apple-oss-distributions/xnu/blob/main/bsd/kern/proc_info.c>
//! - Debugger entitlement: <https://developer.apple.com/documentation/bundleresources/entitlements/com.apple.security.cs.debugger>

mod inspector;
pub mod libproc;

pub use inspector::{MAX_FDS_TO_INSPECT, MAX_TREE_PROCESSES, MacosProcessInspector};

#[cfg(test)]
mod tests;
