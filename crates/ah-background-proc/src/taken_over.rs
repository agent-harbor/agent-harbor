// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The per-process state the manager owns for a **taken-over** command: its
//! containment handle and, when one was allocated, its terminal.
//!
//! A taken-over command (`auto_background`) returned a synthetic exit code to
//! the third-party agent, so the agent harness no longer owns it: Agent Harbor
//! is the sole owner and must terminate and reap the whole tree before the
//! session reaches a terminal state (`specs/Agent-Anti-Halting.md` §
//! "Cleanup Safety Guarantees" items 1 and 2). This type pairs the
//! [`TreeContainment`] that does the terminating with the optional
//! [`TerminalSession`] that makes `pty-snapshot` and `send-keys` work.

#![cfg(unix)]

use crate::containment::{DEFAULT_FORCE_TIMEOUT, DEFAULT_GRACEFUL_TIMEOUT, TreeContainment};
use crate::pty_screen::TerminalSession;

/// The manager-owned state for one taken-over process tree.
#[derive(Debug)]
pub(crate) struct TakenOver {
    /// Containment over the whole tree (never a bare pid).
    pub(crate) containment: TreeContainment,
    /// The process's terminal, when the takeover allocated a PTY for it;
    /// `None` for a tree taken over without an interactive terminal.
    pub(crate) terminal: Option<TerminalSession>,
}

impl TakenOver {
    /// Terminate and reap the whole tree with the containment sequence.
    ///
    /// Drops the terminal first so the reader thread stops and the PTY master
    /// closes before the tree is signalled. Returns any pids still alive after
    /// the escalation (empty on success).
    pub(crate) fn terminate(mut self) -> Vec<u32> {
        // Closing the PTY master before the kill hangs up the slave, which is
        // also the first nudge toward exit for a process blocked on terminal
        // I/O.
        self.terminal = None;
        self.containment.terminate(DEFAULT_GRACEFUL_TIMEOUT, DEFAULT_FORCE_TIMEOUT)
    }

    /// Give the tree back without terminating it: the takeover was reserved
    /// and then not completed, so the command is still the agent's.
    ///
    /// Drops the terminal — nothing of this reservation survives it — and
    /// undoes the containment's own changes to the tree
    /// ([`TreeContainment::release`]).
    pub(crate) fn release(mut self) {
        self.terminal = None;
        self.containment.release();
    }
}
