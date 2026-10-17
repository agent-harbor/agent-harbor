// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! macOS blocked-process classification (anti-halting status M12), in the
//! degraded mode `specs/Agent-Anti-Halting.md` § "macOS Degraded Mode"
//! describes: no `task_for_pid`, so no system call, wait channel or
//! registers — only what `libproc` serves to a process of the same user.
//!
//! # Levels
//!
//! - [`l0_basic`] — one snapshot: thread run states, scheduler CPU usage,
//!   controlling terminal, and the descriptor inventory (terminal on stdin,
//!   TCP sockets and their states, pipes).
//! - [`l1_fd`] — two snapshots: CPU and system-call deltas separate a
//!   user-space spin, a polling loop, a working process and a fully
//!   quiescent one, and confirm the descriptor reading across the interval.
//! - [`l2_stack`] — `sample(1)` stacks
//!   ([`crate::stack::macos`]): the innermost frame of each blocked thread is
//!   the call it is blocked in; the stack similarity of a hot thread tells a
//!   busy loop from normal execution.
//! - L3 is socket inspection ([`crate::network::macos`]), applied by the
//!   engine.
//!
//! [`MacosClassifier`] implements [`crate::Classifier`] with L0 and L1;
//! [`crate::engine::HangDiagnosticEngine`] runs the whole ladder.

pub mod classifier;
pub mod l0_basic;
pub mod l1_fd;
pub mod l2_stack;
pub mod snapshot;

pub use classifier::{L1_INTERVAL, MACOS_DEGRADED_NOTE, MacosClassifier};
pub use snapshot::{ActivityDelta, ProcessSnapshot};

#[cfg(test)]
mod tests;
