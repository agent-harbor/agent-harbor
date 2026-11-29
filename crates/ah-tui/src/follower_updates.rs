// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What an in-process follower (`ah session view`) tells its viewer besides
//! the agent's output bytes.
//!
//! The output arrives as chunks on the viewer's `live_pty_rx`. Two other
//! things arrive beside it, on one channel of [`FollowerUpdate`]s:
//!
//! - **The agent's terminal size.** The followed terminal's grid must be the
//!   agent's: an agent draws for its own width, and a grid of another width
//!   wraps and scrambles every line (the operator's report of 2026-11-05: a
//!   197-column agent drawn into the viewer's fixed 120-column grid). A size
//!   applies at a point in the byte stream, so each one names how many output
//!   chunks precede it, and [`ResizeSequencer`] applies it just before the
//!   chunk that follows it — not when it happens to be received, which,
//!   across two channels, may be before or after output it follows.
//! - **The snapshot-moment index** (Session-Sharing M14), fetched while the
//!   viewer already shows the terminal rather than before it opens: building
//!   it can take the server seconds, and the terminal does not depend on it.

use std::collections::VecDeque;

/// The agent's terminal size, effective after the first `before_chunk` output
/// chunks on the viewer's `live_pty_rx` (and before the next one).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AgentGridResize {
    pub cols: u16,
    pub rows: u16,
    /// Output chunks sent on `live_pty_rx` before this size took effect.
    pub before_chunk: u64,
}

/// One update from an in-process follower to its viewer.
#[derive(Clone, Debug)]
pub enum FollowerUpdate {
    /// The agent's terminal changed size (or announced it on attach).
    AgentGridResize(AgentGridResize),
    /// The session's snapshot-moment index arrived.
    MomentIndex(Box<ah_rest_api_contract::RecordingMomentIndexResponse>),
    /// An intent the daemon delivers to this viewer (M9e, `specs/Intents.md`
    /// § "Open a session popup"): a popup to open, or Switch Account with its
    /// account preselected.
    Intent(ah_core::dashboard_wire::ViewerIntent),
}

/// Applies [`AgentGridResize`]s at their place in the output stream.
///
/// The viewer reports each output chunk it feeds ([`Self::chunk_fed`]) and
/// each size it receives ([`Self::push`]); before feeding a chunk it applies
/// the sizes [`Self::due`] then. Sizes are sent in stream order, so they are
/// due in the order received.
#[derive(Debug, Default)]
pub struct ResizeSequencer {
    pending: VecDeque<AgentGridResize>,
    fed: u64,
}

impl ResizeSequencer {
    pub fn new() -> Self {
        Self::default()
    }

    /// A size received from the follower.
    pub fn push(&mut self, resize: AgentGridResize) {
        self.pending.push_back(resize);
    }

    /// The sizes (cols, rows) to apply now, before the next chunk is fed:
    /// those that took effect after no more chunks than have been fed.
    pub fn due(&mut self) -> Vec<(u16, u16)> {
        let mut due = Vec::new();
        while let Some(next) = self.pending.front() {
            if next.before_chunk > self.fed {
                break;
            }
            due.push((next.cols, next.rows));
            self.pending.pop_front();
        }
        due
    }

    /// One more output chunk was fed.
    pub fn chunk_fed(&mut self) {
        self.fed += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resize(cols: u16, rows: u16, before_chunk: u64) -> AgentGridResize {
        AgentGridResize {
            cols,
            rows,
            before_chunk,
        }
    }

    #[test]
    fn a_size_announced_before_any_output_applies_before_the_first_chunk() {
        let mut seq = ResizeSequencer::new();
        seq.push(resize(197, 42, 0));
        assert_eq!(seq.due(), vec![(197, 42)]);
        assert_eq!(seq.due(), Vec::<(u16, u16)>::new(), "applied once");
    }

    /// A size received while chunks sent before it are still queued waits
    /// for them: they were drawn for the old size.
    #[test]
    fn a_size_waits_for_the_output_sent_before_it() {
        let mut seq = ResizeSequencer::new();
        seq.push(resize(100, 30, 2));
        assert!(seq.due().is_empty(), "chunk 0 precedes it");
        seq.chunk_fed();
        assert!(seq.due().is_empty(), "chunk 1 precedes it");
        seq.chunk_fed();
        assert_eq!(seq.due(), vec![(100, 30)], "due before chunk 2");
    }

    #[test]
    fn sizes_apply_in_stream_order() {
        let mut seq = ResizeSequencer::new();
        seq.push(resize(80, 24, 0));
        seq.push(resize(100, 30, 0));
        seq.push(resize(120, 40, 1));
        assert_eq!(seq.due(), vec![(80, 24), (100, 30)]);
        seq.chunk_fed();
        assert_eq!(seq.due(), vec![(120, 40)]);
    }
}
