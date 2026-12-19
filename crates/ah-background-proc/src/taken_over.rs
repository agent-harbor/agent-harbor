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
use crate::handover::HandoverItem;
use crate::pty_screen::TerminalSession;

/// The manager-owned state for one taken-over process tree.
#[derive(Debug)]
pub(crate) struct TakenOver {
    /// Containment over the whole tree (never a bare pid).
    pub(crate) containment: TreeContainment,
    /// The process's terminal, when the takeover allocated a PTY for it;
    /// `None` for a tree taken over without an interactive terminal.
    pub(crate) terminal: Option<TerminalSession>,
    /// The hand-over while the command is **with a person**
    /// (`ah agent ask-user`); `None` while it is the agent's.
    pub(crate) with_person: Option<HandoverItem>,
    /// The terminal's byte count at the latest hand-back; `None` until the
    /// command is first handed back. A deadline or a secret prompt routes it
    /// to a person again only when the command wrote more since, so the
    /// prompt a person handed back does not bounce straight back to them
    /// ([`Self::wrote_since_hand_back`]).
    pub(crate) bytes_at_hand_back: Option<u64>,
    /// The terminal's byte count the secret-prompt check last looked at; the
    /// screen is rendered again only when it changed.
    pub(crate) screen_checked_at: Option<u64>,
    /// Since when a secret prompt has been on the screen, as the watchdog
    /// first saw it.
    pub(crate) secret_prompt_since: Option<std::time::Instant>,
    /// How the tree's root ended, as the owner reported it
    /// ([`crate::BackgroundProcessManager::record_exit`]).
    pub(crate) exit: Option<crate::handover::CommandExit>,
    /// When the watchdog first found the tree gone while it was with a person
    /// and no exit was recorded: the start of [`crate::EXIT_REPORT_GRACE`].
    pub(crate) gone_since: Option<std::time::Instant>,
}

impl TakenOver {
    /// A tree just taken over: the agent's, with no person involved.
    pub(crate) fn new(containment: TreeContainment, terminal: Option<TerminalSession>) -> Self {
        Self {
            containment,
            terminal,
            with_person: None,
            bytes_at_hand_back: None,
            screen_checked_at: None,
            secret_prompt_since: None,
            exit: None,
            gone_since: None,
        }
    }

    /// The last `max_lines` non-empty lines of the terminal's screen, empty
    /// without a terminal.
    pub(crate) fn last_output(&self, max_lines: usize) -> Vec<String> {
        self.terminal
            .as_ref()
            .map(|terminal| terminal.snapshot(max_lines).recent_output)
            .unwrap_or_default()
    }

    /// Look at the screen again if the command wrote since the last look, and
    /// keep [`Self::secret_prompt_since`] current: set (at `now`, or kept)
    /// while the prompt is a secret one printed after the latest hand-back,
    /// cleared otherwise. Costs one atomic load when nothing was written.
    /// Only a command on a pseudo-terminal is looked at.
    pub(crate) fn watch_for_secret_prompt(&mut self, now: std::time::Instant) {
        let Some(terminal) = self.terminal.as_ref().filter(|terminal| terminal.is_terminal())
        else {
            return;
        };
        let bytes = terminal.total_bytes();
        if self.screen_checked_at == Some(bytes) {
            return;
        }
        self.screen_checked_at = Some(bytes);
        let secret = self.wrote_since_hand_back()
            && terminal
                .prompt_line()
                .is_some_and(|line| crate::handover::is_secret_prompt(&line));
        self.secret_prompt_since = if secret {
            Some(self.secret_prompt_since.unwrap_or(now))
        } else {
            None
        };
    }

    /// Whether the screen may show a prompt the person has not seen: the
    /// command was never handed back, or its terminal wrote since the latest
    /// hand-back (its byte counter moved; the echo of keys counts, and so
    /// does a prompt printed again with the same text). `false` means **the
    /// same prompt** the person handed back is still the screen
    /// (`specs/Agent-Anti-Halting.md` § "Routing without the agent", "After a
    /// hand-back"). One atomic load.
    pub(crate) fn wrote_since_hand_back(&self) -> bool {
        match (self.bytes_at_hand_back, self.terminal.as_ref()) {
            (None, _) => true,
            (Some(at), Some(terminal)) => terminal.total_bytes() > at,
            (Some(_), None) => false,
        }
    }

    /// The command was handed back to the agent: remember how much it had
    /// written, so only a prompt it prints after this counts.
    pub(crate) fn handed_back(&mut self) {
        self.bytes_at_hand_back = self.terminal.as_ref().map(TerminalSession::total_bytes);
        self.screen_checked_at = None;
        self.secret_prompt_since = None;
    }

    /// Whether the tree has ended: no member of it is still running.
    pub(crate) fn has_ended(&self) -> bool {
        self.containment.members().is_empty()
    }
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
