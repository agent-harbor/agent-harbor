// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet-Connect M9: the executor-side decisions behind `AttachSessionTerminal`.
//!
//! The transport is a long-lived bidirectional QUIC stream, but nothing in this
//! module knows that. What lives here is the part that can be *wrong*: which
//! frames a read-only attachment is allowed to send, what size the shared PTY
//! must be, and what an attach is answered with. Keeping it transport-free is
//! what lets those rules be tested against the cases that matter — a bypassed
//! edge filter, a detaching client, a viewport of zero — instead of only
//! against whatever a live QUIC session happens to produce.
//!
//! See [Executor-Enrollment.md](../../../specs/Executor-Enrollment.md)
//! §`AttachSessionTerminal`.

use std::collections::BTreeMap;

use crate::FollowerToServer;

/// Whether an attachment may type.
///
/// Resolved server-side from `executor.attach_terminal`, and enforced AGAIN
/// here. The executor does not trust the edge to have filtered: a compromised
/// or simply buggy server must not be able to turn a read-only grant into a
/// read-write one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttachMode {
    ReadWrite,
    ReadOnly,
}

/// How much scrollback to replay before live frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum BacklogRequest {
    /// Enough to reconstruct the visible screen. The default, because an
    /// attaching terminal should paint what is on screen rather than start
    /// blank and wait for the next keystroke to produce output.
    #[default]
    FromLastClear,
    /// A fixed byte budget.
    Bytes(usize),
    /// Nothing; subscribe live immediately.
    None,
}

/// Why an attach was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttachErrCode {
    SessionNotFound,
    NoLiveExecution,
    /// The execution has already finished: there is a recording to read, but
    /// no PTY to attach to.
    AlreadyTerminal,
}

impl AttachErrCode {
    /// The wire spelling, which is also what a client matches on.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SessionNotFound => "session_not_found",
            Self::NoLiveExecution => "no_live_execution",
            Self::AlreadyTerminal => "already_terminal",
        }
    }
}

/// A terminal viewport.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Viewport {
    pub cols: u16,
    pub rows: u16,
}

/// Identifies one attachment for the lifetime of its stream.
pub type AttachmentId = u64;

/// Every live attachment to one execution's PTY.
///
/// The PTY is shared, so its size is negotiated rather than commanded: it is
/// sized to the SMALLEST attached viewport, which is tmux's rule and the only
/// one under which no attached client sees a truncated screen.
#[derive(Debug, Default)]
pub struct AttachRegistry {
    /// Ordered so the negotiated size is deterministic for a given set of
    /// attachments rather than dependent on hash iteration order — a resize
    /// that flickered between two equal minima would be visible to users.
    viewports: BTreeMap<AttachmentId, Viewport>,
    modes: BTreeMap<AttachmentId, AttachMode>,
    next_id: AttachmentId,
}

impl AttachRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register an attachment, returning its id and the newly negotiated size.
    pub fn attach(&mut self, mode: AttachMode, viewport: Viewport) -> (AttachmentId, Viewport) {
        let id = self.next_id;
        self.next_id += 1;
        self.viewports.insert(id, viewport);
        self.modes.insert(id, mode);
        (id, self.negotiated_size().expect("just inserted one"))
    }

    /// Drop an attachment and recompute.
    ///
    /// Returns the new negotiated size, or `None` when nothing is attached any
    /// more. Detaching may GROW the PTY back: the smallest viewport leaving is
    /// exactly when the constraint relaxes.
    pub fn detach(&mut self, id: AttachmentId) -> Option<Viewport> {
        self.viewports.remove(&id);
        self.modes.remove(&id);
        self.negotiated_size()
    }

    /// A client resized its own terminal.
    pub fn resize(&mut self, id: AttachmentId, viewport: Viewport) -> Option<Viewport> {
        if self.viewports.contains_key(&id) {
            self.viewports.insert(id, viewport);
        }
        self.negotiated_size()
    }

    pub fn is_empty(&self) -> bool {
        self.viewports.is_empty()
    }

    pub fn len(&self) -> usize {
        self.viewports.len()
    }

    /// The size the PTY must take: the smallest attached viewport.
    ///
    /// Zero dimensions are ignored rather than allowed to win. A client that
    /// reports `0` has not told us its size — a terminal being set up, or one
    /// that never learned — and letting that collapse the shared PTY to
    /// nothing would blank the screen for everyone else.
    pub fn negotiated_size(&self) -> Option<Viewport> {
        let cols = self.viewports.values().map(|v| v.cols).filter(|c| *c > 0).min();
        let rows = self.viewports.values().map(|v| v.rows).filter(|r| *r > 0).min();
        match (cols, rows) {
            (Some(cols), Some(rows)) => Some(Viewport { cols, rows }),
            // Attached, but nobody has stated a usable size yet.
            _ if !self.viewports.is_empty() => None,
            _ => None,
        }
    }

    pub fn mode(&self, id: AttachmentId) -> Option<AttachMode> {
        self.modes.get(&id).copied()
    }

    /// Every attachment that should receive PTY output.
    ///
    /// Output fans out to ALL of them, read-only included — a viewer that
    /// stopped receiving when someone else attached would be a strange kind of
    /// viewer. Input interleaving is deliberately not arbitrated here: tmux
    /// shares a window the same way, and this is a collaboration feature
    /// rather than a race to be prevented.
    pub fn output_targets(&self) -> Vec<AttachmentId> {
        self.viewports.keys().copied().collect()
    }

    /// Whether a frame from `id` may reach the PTY.
    ///
    /// This is the read-only enforcement, and it lives on the executor for a
    /// reason the spec states outright: the executor drops `Keystrokes` on a
    /// read-only stream rather than trusting the server to have filtered them.
    /// A `Resize` from a read-only attachment IS honoured — it describes the
    /// viewer's own window, and refusing it would show them a truncated screen
    /// while changing nothing for anyone else.
    pub fn admits(&self, id: AttachmentId, frame: &FollowerToServer) -> bool {
        let Some(mode) = self.mode(id) else {
            // An unknown attachment has already detached; its frames are late
            // and must not reach a PTY that has moved on.
            return false;
        };
        match frame {
            FollowerToServer::Keystrokes(_) => mode == AttachMode::ReadWrite,
            // Resize and Ping carry no input; a viewer may send both.
            _ => true,
        }
    }
}

// ---------------------------------------------------------------------------
// Backlog replay
// ---------------------------------------------------------------------------

/// The ANSI sequences that clear the screen.
///
/// `ESC[2J` erases the display and `ESC[3J` also drops the scrollback; both
/// mean everything before them is no longer on screen. `ESC[H` alone is a
/// cursor home, NOT a clear — a program that homes the cursor and overwrites
/// is common, and treating it as a clear would replay too little.
const CLEAR_SEQUENCES: [&[u8]; 2] = [b"\x1b[2J", b"\x1b[3J"];

/// How much of `buffered` to replay so an attaching terminal paints the
/// current screen rather than starting blank.
///
/// Returns a slice of the caller's buffer rather than a copy: the backlog can
/// be megabytes, and an attach is not a reason to duplicate it.
pub fn backlog_slice(buffered: &[u8], request: BacklogRequest) -> &[u8] {
    match request {
        BacklogRequest::None => &[],
        BacklogRequest::Bytes(n) => {
            let start = buffered.len().saturating_sub(n);
            &buffered[start..]
        }
        BacklogRequest::FromLastClear => match last_clear_index(buffered) {
            // Everything since the screen was last cleared — which is exactly
            // what is on screen now, and no more.
            Some(index) => &buffered[index..],
            // Never cleared: the whole buffer is the screen's history. Replay
            // it all rather than guessing at a window, since guessing wrong
            // leaves the terminal painted with a fragment.
            None => buffered,
        },
    }
}

/// Where the last screen-clear starts, if there is one.
fn last_clear_index(buffered: &[u8]) -> Option<usize> {
    let mut found = None;
    for sequence in CLEAR_SEQUENCES {
        if sequence.len() > buffered.len() {
            continue;
        }
        for start in (0..=buffered.len() - sequence.len()).rev() {
            if &buffered[start..start + sequence.len()] == sequence {
                found = Some(found.map_or(start, |f: usize| f.max(start)));
                break;
            }
        }
    }
    found
}
