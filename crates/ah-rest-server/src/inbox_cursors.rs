// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Inbox cursors: each user's walk through the inbox, shared by every
//! front-end of that user (`specs/REST-Service/API.md` § "Inbox cursors",
//! FES-AREQ11; milestone FES-M13).
//!
//! The rules are pure functions over a [`Walk`] (the stored state) and the
//! selector's current order, so they are tested without a server
//! (`inbox_cursors_tests.rs`), and `ahead` is the same rule applied to a copy:
//!
//! - [`Direction::Next`] goes to the first item of the order that is neither
//!   the item the cursor is on nor visited in the current lap. When every item
//!   has been visited in this lap, a new lap starts at the top of the order.
//!   The item left is pushed onto the visited stack.
//! - [`Direction::Prev`] pops the visited stack to the most recent item still
//!   listed, discarding those that left. With nothing left on the stack it
//!   steps back one place in the order, so Prev at the first item wraps to the
//!   last (operator, 2026-11-26).
//! - A move with nowhere to go (no item, or only the one the cursor is on)
//!   changes nothing.
//! - An item that left the inbox is on no cursor: a cursor on it is on nothing.
//!
//! [`reconcile`] adds the proposed § "Fast Next and Prev": a press that names
//! the version it was made against and the item the front-end already shows
//! lands there when that version is still current.
//!
//! [`move_cursor`] runs a move against the store: read the row, apply the
//! rule, compare-and-swap the row, retrying when another device moved the
//! cursor in between. [`CursorMoves`] tells every inbox stream of the same
//! user about it.

use std::sync::Arc;

use ah_local_db::{InboxCursorKey, InboxCursorRecord, InboxCursorStore};
pub use ah_rest_api_contract::{
    INBOX_CURSOR_AHEAD, InboxCursorAhead, InboxCursorMoveRequest, InboxCursorPosition,
};
use tokio::sync::broadcast;

/// A cursor's state: the item it is on, its visited stack (oldest first),
/// where its current lap begins in that stack, and its version.
pub type Walk = InboxCursorRecord;

/// The most items a visited stack keeps; older ones are dropped. Prev past
/// them steps back through the order, as it does past an empty stack.
pub const MAX_VISITED: usize = 256;

/// How many times a move is retried when another device moved the cursor
/// between its read and its write. Each retry re-reads the row, so only a
/// sustained burst from several devices exhausts it.
const MOVE_ATTEMPTS: usize = 8;

/// Which way a press goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Next,
    Prev,
}

impl Direction {
    /// The path segment naming it (`…/cursors/{name}/next`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Next => "next",
            Self::Prev => "prev",
        }
    }
}

/// The item `walk` is on, if it is still listed in `order`.
pub fn on_listed<'a>(walk: &'a Walk, order: &[String]) -> Option<&'a str> {
    walk.item_id.as_deref().filter(|id| order.iter().any(|listed| listed == id))
}

/// Where one press of `dir` takes `walk` over `order`, or `None` when there
/// is nowhere to go (module docs). The result's version is one more.
pub fn step(walk: &Walk, order: &[String], dir: Direction) -> Option<Walk> {
    match dir {
        Direction::Next => step_next(walk, order),
        Direction::Prev => step_prev(walk, order),
    }
}

fn step_next(walk: &Walk, order: &[String]) -> Option<Walk> {
    let current = on_listed(walk, order);
    let lap = walk.visited.get(walk.lap_start.min(walk.visited.len())..).unwrap_or_default();
    let unvisited = order
        .iter()
        .find(|id| Some(id.as_str()) != current && !lap.iter().any(|seen| seen == *id));
    let (target, new_lap) = match unvisited {
        Some(target) => (target, false),
        // Every item was visited in this lap: start over from the top.
        None => (order.iter().find(|id| Some(id.as_str()) != current)?, true),
    };
    let mut next = walk.clone();
    if let Some(current) = current {
        next.visited.push(current.to_string());
    }
    if new_lap {
        // The item left closes the old lap; the new one has visited nothing.
        next.lap_start = next.visited.len();
    }
    next.item_id = Some(target.clone());
    next.version = walk.version + 1;
    bound_visited(&mut next);
    Some(next)
}

fn step_prev(walk: &Walk, order: &[String]) -> Option<Walk> {
    let current = on_listed(walk, order);
    let mut next = walk.clone();
    let listed = |id: &str| order.iter().any(|listed| listed == id);
    while let Some(top) = next.visited.pop() {
        if listed(&top) && Some(top.as_str()) != current {
            next.lap_start = next.lap_start.min(next.visited.len());
            next.item_id = Some(top);
            next.version = walk.version + 1;
            return Some(next);
        }
    }
    next.lap_start = 0;
    // Nothing left to return to: one place back in the order, the last item
    // from the first one or from none.
    let target = match current.and_then(|id| order.iter().position(|listed| listed == id)) {
        Some(0) | None => order.last()?,
        Some(position) => &order[position - 1],
    };
    if Some(target.as_str()) == current {
        return None;
    }
    next.item_id = Some(target.clone());
    next.version = walk.version + 1;
    Some(next)
}

/// Drop the oldest visited items past [`MAX_VISITED`], keeping the lap's
/// start on the same item.
fn bound_visited(walk: &mut Walk) {
    let excess = walk.visited.len().saturating_sub(MAX_VISITED);
    if excess > 0 {
        walk.visited.drain(..excess);
        walk.lap_start = walk.lap_start.saturating_sub(excess);
    }
}

/// [`step`], reconciled with what the front-end already shows (§ "Fast Next
/// and Prev", proposed): when `request.expected_version` is `walk`'s version
/// and `request.landed_on` is listed, the cursor lands on it. A Prev onto a
/// visited item pops the stack down to it; a Next pushes the item left, as
/// any Next does. A stale or absent version, or an item no longer listed,
/// leaves the server's own rules.
pub fn reconcile(
    walk: &Walk,
    order: &[String],
    dir: Direction,
    request: &InboxCursorMoveRequest,
) -> Option<Walk> {
    let ruled = step(walk, order, dir);
    let current = request.expected_version == Some(walk.version);
    let Some(landed_on) = request.landed_on.as_ref().filter(|id| current && order.contains(id))
    else {
        return ruled;
    };
    if ruled.as_ref().and_then(|walk| walk.item_id.as_ref()) == Some(landed_on) {
        return ruled;
    }
    let on = on_listed(walk, order);
    if on == Some(landed_on.as_str()) {
        // The screen already shows the item the cursor is on: nothing moves.
        return None;
    }
    let mut next = walk.clone();
    match dir {
        Direction::Next => {
            if let Some(on) = on {
                next.visited.push(on.to_string());
            }
        }
        Direction::Prev => {
            if let Some(position) = next.visited.iter().rposition(|id| id == landed_on) {
                next.visited.truncate(position);
            }
        }
    }
    next.lap_start = next.lap_start.min(next.visited.len());
    next.item_id = Some(landed_on.clone());
    next.version = walk.version + 1;
    bound_visited(&mut next);
    Some(next)
}

/// The items the next [`INBOX_CURSOR_AHEAD`] presses each way land on, if
/// nothing changes in between (§ "Fast Next and Prev", proposed).
pub fn ahead(walk: &Walk, order: &[String]) -> InboxCursorAhead {
    let targets = |dir| {
        let mut walk = walk.clone();
        let mut targets = Vec::with_capacity(INBOX_CURSOR_AHEAD);
        while targets.len() < INBOX_CURSOR_AHEAD {
            let Some(moved) = step(&walk, order, dir) else {
                break;
            };
            targets.extend(moved.item_id.clone());
            walk = moved;
        }
        targets
    };
    InboxCursorAhead {
        next: targets(Direction::Next),
        prev: targets(Direction::Prev),
        based_on: walk.version,
    }
}

/// `walk`'s position as the wire carries it: the item it is on (if still
/// listed) and its `ahead`.
pub fn position(name: &str, walk: &Walk, order: &[String]) -> InboxCursorPosition {
    InboxCursorPosition {
        name: name.to_string(),
        item_id: on_listed(walk, order).map(str::to_string),
        visited_depth: walk.visited.len() as u64,
        cursor_version: walk.version,
        ahead: ahead(walk, order),
    }
}

/// The owner of a caller's cursors: the caller's user id, or `""` for a
/// single-user server's operator who names none. The cursor routes key their
/// cursors by it and every inbox stream follows the moves of its caller's,
/// so one user's devices walk one inbox (operator, 2026-11-26).
pub fn cursor_owner(
    principal: Option<&crate::middleware::tenant::AuthenticatedTenantPrincipal>,
) -> String {
    principal.and_then(|principal| principal.user_id.clone()).unwrap_or_default()
}

/// A cursor move, as the inbox streams of its owner announce it.
#[derive(Debug, Clone)]
pub struct CursorMove {
    pub org_id: String,
    pub owner_user_id: String,
    pub position: InboxCursorPosition,
}

/// The moves of every cursor of this server, for the inbox streams
/// (`handlers::inbox_events`). Each stream keeps the moves of its own caller.
#[derive(Clone)]
pub struct CursorMoves(broadcast::Sender<Arc<CursorMove>>);

impl Default for CursorMoves {
    fn default() -> Self {
        // A stream that falls this far behind resynchronises its reader,
        // who reads the cursor again (`GET /api/v1/inbox?cursor=`).
        Self(broadcast::channel(64).0)
    }
}

impl CursorMoves {
    /// Every move from now on.
    pub fn subscribe(&self) -> broadcast::Receiver<Arc<CursorMove>> {
        self.0.subscribe()
    }

    /// Announce `moved`; nobody listening is not an error.
    pub fn publish(&self, moved: CursorMove) {
        let _ = self.0.send(Arc::new(moved));
    }
}

/// What a move did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoveOutcome {
    /// The cursor after the move (as before it when nothing moved).
    pub walk: Walk,
    /// Whether it moved.
    pub moved: bool,
}

/// Move the cursor `key` one press of `dir` over `order`, in the store
/// `db`, reconciling `request` (module docs). A move another device made
/// between this one's read and write is not lost: the write fails on the
/// version and this move is computed again on top of it.
pub async fn move_cursor(
    db: &ah_local_db::Database,
    key: &InboxCursorKey,
    order: &[String],
    dir: Direction,
    request: &InboxCursorMoveRequest,
) -> anyhow::Result<MoveOutcome> {
    for _ in 0..MOVE_ATTEMPTS {
        let mut tx = db.begin_tenant_tx(&key.org_id).await?;
        let walk = InboxCursorStore::get(&mut tx, key).await?.unwrap_or_default();
        let Some(next) = reconcile(&walk, order, dir, request) else {
            tx.rollback().await?;
            return Ok(MoveOutcome { walk, moved: false });
        };
        if InboxCursorStore::compare_and_swap(&mut tx, key, walk.version, &next).await? {
            tx.commit().await?;
            return Ok(MoveOutcome {
                walk: next,
                moved: true,
            });
        }
        tx.rollback().await?;
    }
    anyhow::bail!(
        "inbox cursor {}: {MOVE_ATTEMPTS} moves by other devices came first",
        key.name
    )
}

/// The cursor `key` as stored, never moved when absent.
pub async fn read_cursor(db: &ah_local_db::Database, key: &InboxCursorKey) -> anyhow::Result<Walk> {
    let mut tx = db.begin_tenant_read_tx(&key.org_id).await?;
    let walk = InboxCursorStore::get(&mut tx, key).await?.unwrap_or_default();
    tx.rollback().await?;
    Ok(walk)
}

#[cfg(test)]
#[path = "inbox_cursors_tests.rs"]
mod tests;
