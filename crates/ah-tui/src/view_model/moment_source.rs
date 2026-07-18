// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Moment-source seam for the session viewer's snapshot-moment scrubbing
//! (Session-Sharing **M14**).
//!
//! Snapshot-moment scrubbing (`navigate_to_previous/next_snapshot`) needs an
//! ordered list of terminal moments to move between. Where that list comes from
//! depends on whether the viewer is the session **leader** or a **follower**:
//!
//! - **Leader** (the local daemon owns the authoritative `recording.ahr`): the
//!   viewer holds the full [`TerminalState`], so the moments are simply the
//!   replayed recording's `all_snapshots()`. No RPCs are issued.
//!   ⇒ [`LocalMomentSource`].
//! - **Follower** (`ah session view` over a live passthrough): the low-latency
//!   passthrough carries no `Snapshot` frames, so `all_snapshots()` is empty.
//!   The moments are sourced from the M13 moment-index RPC
//!   ([`crate`]'s [`RecordingRpc::recording_moments`]) and reconciled with any
//!   live-observed markers. ⇒ [`RpcMomentSource`].
//!
//! Selecting between the two at viewer construction is the explicit, tested
//! leader-vs-follower decision M14 requires (see
//! `Session-Sharing.md` §"Following a Session: Leader Fast-Path vs Follower
//! RPCs"). The live terminal always keeps riding the passthrough; only the
//! moment index and the pre-backlog seek go through RPCs.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use ah_recorder::{ColumnIndex, LineIndex, Snapshot, TerminalState};
use ah_rest_api_contract::{
    RecordingMoment, RecordingMomentIndexResponse, RecordingSeekRequest, RecordingSeekResponse,
};
use async_trait::async_trait;

/// Build a viewer [`Snapshot`] (a scrubbing moment) from an M13
/// [`RecordingMoment`]. The `terminal_line` / `column` come straight from the
/// server's replay of the same recording, so navigating to the moment scrolls
/// to the exact scrollback line a local leader's `all_snapshots()` would.
pub fn snapshot_from_moment(moment: &RecordingMoment) -> Snapshot {
    Snapshot {
        ts_ns: moment.ts_ns,
        label: moment.label.clone(),
        kind: None,
        anchor_byte: moment.anchor_byte,
        line: LineIndex(moment.terminal_line),
        column: ColumnIndex(moment.column),
        indicator_line: None,
    }
}

/// The source of the session viewer's ordered snapshot-moment index.
///
/// The leader reads it locally ([`LocalMomentSource`]); a follower reads it from
/// the M13 moment-index RPC ([`RpcMomentSource`]). `is_rpc()` makes the choice
/// explicit so the scrubbing code can decide whether a pre-backlog moment needs
/// a seek RPC (follower) or is always in the local buffer (leader).
pub trait MomentSource {
    /// The ordered scrubbing moments aligned to the viewer's byte stream.
    fn moments(&self) -> Vec<Snapshot>;

    /// `true` for the follower RPC path; `false` for the local leader path.
    fn is_rpc(&self) -> bool;
}

/// Leader path: the moments are the local recording's `all_snapshots()`. Issues
/// no RPCs — every moment is already in the fully-held local buffer.
pub struct LocalMomentSource {
    state: Rc<RefCell<TerminalState>>,
}

impl LocalMomentSource {
    /// Build a local moment source over the viewer's recording terminal state.
    pub fn new(state: Rc<RefCell<TerminalState>>) -> Self {
        Self { state }
    }
}

impl MomentSource for LocalMomentSource {
    fn moments(&self) -> Vec<Snapshot> {
        self.state.borrow().all_snapshots().to_vec()
    }

    fn is_rpc(&self) -> bool {
        false
    }
}

/// Follower path: the moments come from the M13 moment-index RPC, reconciled
/// with any live-observed markers so the two never produce duplicate or
/// oscillating markers.
pub struct RpcMomentSource {
    /// Moments sourced from the M13 moment-index RPC (authoritative).
    rpc_index: Vec<Snapshot>,
    /// The live passthrough terminal state, when attached. Any snapshots it has
    /// observed live are reconciled with `rpc_index` by `anchor_byte`.
    live: Option<Rc<RefCell<TerminalState>>>,
}

impl RpcMomentSource {
    /// Build a follower moment source from a pre-fetched RPC moment index.
    pub fn new(rpc_index: Vec<Snapshot>) -> Self {
        Self {
            rpc_index,
            live: None,
        }
    }

    /// Build a follower moment source from a raw M13 moment-index response.
    pub fn from_response(response: &RecordingMomentIndexResponse) -> Self {
        Self::new(response.moments.iter().map(snapshot_from_moment).collect())
    }

    /// Attach the live passthrough terminal so live-observed markers reconcile
    /// with the RPC index (deliverable 4). Returns `self` for builder use.
    pub fn with_live(mut self, live: Rc<RefCell<TerminalState>>) -> Self {
        self.live = Some(live);
        self
    }

    /// The raw RPC-sourced moments, before live reconciliation.
    pub fn rpc_index(&self) -> &[Snapshot] {
        &self.rpc_index
    }
}

impl MomentSource for RpcMomentSource {
    fn moments(&self) -> Vec<Snapshot> {
        let live = self
            .live
            .as_ref()
            .map(|s| s.borrow().all_snapshots().to_vec())
            .unwrap_or_default();
        reconcile_moments(&self.rpc_index, &live)
    }

    fn is_rpc(&self) -> bool {
        true
    }
}

/// Merge the RPC-sourced moment index with live-observed markers, deduplicated
/// by `anchor_byte` and ordered by it (Session-Sharing M14 deliverable 4).
///
/// The RPC index is authoritative: when a moment at a given `anchor_byte` is
/// present in both, the RPC copy wins (it carries the stable id/label/line the
/// server replayed). A live marker only contributes a *new* moment the server
/// has not yet indexed. Keying strictly by `anchor_byte` is what prevents the
/// duplicate/oscillating markers that would otherwise appear when a live
/// snapshot and its later-indexed RPC copy coexist.
pub fn reconcile_moments(rpc_index: &[Snapshot], live: &[Snapshot]) -> Vec<Snapshot> {
    let mut by_anchor: BTreeMap<u64, Snapshot> = BTreeMap::new();
    // Insert live first so RPC entries overwrite on an anchor collision.
    for snapshot in live {
        by_anchor.insert(snapshot.anchor_byte, snapshot.clone());
    }
    for snapshot in rpc_index {
        by_anchor.insert(snapshot.anchor_byte, snapshot.clone());
    }
    by_anchor.into_values().collect()
}

/// The follower recording RPCs the viewer's scrubbing consumes (Session-Sharing
/// M14). Backed by a real [`ah_rest_client::RestClient`] in production and a
/// call-recording fake in tests. Mirrors the [`SessionShareApi`] seam so the
/// event loop performs the async round-trip while the view model stays sync and
/// RPC-free.
///
/// [`SessionShareApi`]: crate::view_model::share_modal::SessionShareApi
#[async_trait]
pub trait RecordingRpc: Send + Sync {
    /// M13 moment-index RPC: list the session's terminal snapshot-moments.
    async fn recording_moments(
        &self,
        session_id: &str,
    ) -> Result<RecordingMomentIndexResponse, String>;

    /// M13 seek RPC: render the terminal state at a recorded moment (used when
    /// the moment predates the follower's buffered scrollback window).
    async fn recording_seek(
        &self,
        session_id: &str,
        request: &RecordingSeekRequest,
    ) -> Result<RecordingSeekResponse, String>;
}

#[async_trait]
impl RecordingRpc for ah_rest_client::RestClient {
    async fn recording_moments(
        &self,
        session_id: &str,
    ) -> Result<RecordingMomentIndexResponse, String> {
        self.get_recording_moments(session_id).await.map_err(|e| e.to_string())
    }

    async fn recording_seek(
        &self,
        session_id: &str,
        request: &RecordingSeekRequest,
    ) -> Result<RecordingSeekResponse, String> {
        self.seek_recording(session_id, request).await.map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap(anchor: u64, line: usize, label: &str) -> Snapshot {
        Snapshot {
            ts_ns: anchor, // deterministic, unrelated to ordering here
            label: Some(label.to_string()),
            kind: None,
            anchor_byte: anchor,
            line: LineIndex(line),
            column: ColumnIndex(0),
            indicator_line: None,
        }
    }

    #[test]
    fn snapshot_from_moment_maps_line_and_anchor() {
        let moment = RecordingMoment {
            id: "101".to_string(),
            index: 0,
            label: Some("after-one".to_string()),
            ts_ns: 3,
            anchor_byte: 10,
            terminal_line: 4,
            column: 2,
            fs_snapshot_id: None,
        };
        let s = snapshot_from_moment(&moment);
        assert_eq!(s.anchor_byte, 10);
        assert_eq!(s.line, LineIndex(4));
        assert_eq!(s.column, ColumnIndex(2));
        assert_eq!(s.label.as_deref(), Some("after-one"));
    }

    #[test]
    fn reconcile_dedups_by_anchor_rpc_wins() {
        let rpc = vec![snap(10, 4, "rpc-a"), snap(20, 8, "rpc-b")];
        // A live marker duplicates anchor 20 (already indexed) and adds anchor 32.
        let live = vec![snap(20, 8, "live-dup"), snap(32, 12, "live-new")];
        let merged = reconcile_moments(&rpc, &live);
        let anchors: Vec<u64> = merged.iter().map(|m| m.anchor_byte).collect();
        assert_eq!(anchors, vec![10, 20, 32], "no duplicate anchors, sorted");
        // The RPC copy wins on the collision (authoritative label preserved).
        let at20 = merged.iter().find(|m| m.anchor_byte == 20).unwrap();
        assert_eq!(at20.label.as_deref(), Some("rpc-b"));
        // The genuinely-new live marker is retained.
        let at32 = merged.iter().find(|m| m.anchor_byte == 32).unwrap();
        assert_eq!(at32.label.as_deref(), Some("live-new"));
    }

    #[test]
    fn local_source_is_not_rpc_and_rpc_source_is() {
        let state = Rc::new(RefCell::new(TerminalState::new_with_scrollback(
            24, 80, 1000,
        )));
        let local = LocalMomentSource::new(state.clone());
        assert!(!local.is_rpc());
        assert!(local.moments().is_empty());

        let rpc = RpcMomentSource::new(vec![snap(10, 1, "a")]);
        assert!(rpc.is_rpc());
        assert_eq!(rpc.moments().len(), 1);
    }
}
