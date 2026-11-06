// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The terminal viewers attached to each session through this server, and
//! the PTY grid they call for (`specs/WebUI-Terminal-Size.md`, TSIZE-AREQ4 to
//! TSIZE-AREQ6).
//!
//! Every terminal WebSocket joins its session's viewers and reports the grid
//! its panel holds at a fixed font and whether it is active
//! (`{"type":"viewer",...}`). A task per session applies
//! [`ah_recorder::viewer_grid`]'s rule — the smallest active read-write
//! viewer, else the smallest active read-only one — once it settles, and
//! hands the resize to one of the viewers that may resize the session, which
//! sends it the way an explicit resize goes (to the local recorder, or up a
//! relay to the session's machine). A viewer that leaves, or goes inactive,
//! lets the grid grow back.
//!
//! The rule runs where the viewers attach: a hub decides for the browsers
//! attached through it, a daemon for its own. Viewers of one session attached
//! at two servers at once are each sized by their own server's rule.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_recorder::viewer_grid::{DEFAULT_SETTLE, GridNegotiator, ViewerReport, effective_grid};
use tokio::sync::{Notify, mpsc};

/// The viewers of every session attached through this server.
#[derive(Debug, Default)]
pub struct TerminalViewers {
    sessions: Mutex<HashMap<String, Arc<SessionViewers>>>,
}

#[derive(Debug)]
struct SessionViewers {
    state: Mutex<SessionState>,
    changed: Notify,
}

#[derive(Debug)]
struct SessionState {
    // Ordered by joining, so the viewer asked to send a resize is the
    // longest-attached writer, not whichever a hash map yields.
    viewers: BTreeMap<u64, Viewer>,
    negotiator: GridNegotiator,
    next_id: u64,
}

#[derive(Debug)]
struct Viewer {
    report: Option<ViewerReport>,
    /// Whether this viewer's connection may resize the session.
    can_resize: bool,
    resizes: mpsc::UnboundedSender<(u16, u16)>,
}

/// One viewer's membership, shared by the parts of its connection; dropping
/// the last clone leaves.
#[derive(Debug)]
pub struct ViewerHandle {
    session: Arc<SessionViewers>,
    id: u64,
}

/// The resizes a viewer's connection is to send for everyone.
pub type ResizeOrders = mpsc::UnboundedReceiver<(u16, u16)>;

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The viewers of this process's sessions: every terminal WebSocket the
/// process serves, whichever route opened it, joins the same registry, keyed
/// by session id, so a session's viewers are counted together.
pub fn shared() -> &'static Arc<TerminalViewers> {
    static SHARED: std::sync::OnceLock<Arc<TerminalViewers>> = std::sync::OnceLock::new();
    SHARED.get_or_init(|| Arc::new(TerminalViewers::default()))
}

impl TerminalViewers {
    /// Join `session`'s viewers. `can_resize`: the connection may resize the
    /// session (a read-write attachment).
    pub fn join(
        self: &Arc<Self>,
        session: &str,
        can_resize: bool,
    ) -> (Arc<ViewerHandle>, ResizeOrders) {
        self.join_with_settle(session, can_resize, DEFAULT_SETTLE)
    }

    fn join_with_settle(
        self: &Arc<Self>,
        session: &str,
        can_resize: bool,
        settle: Duration,
    ) -> (Arc<ViewerHandle>, ResizeOrders) {
        // The entry is found (or made) and the viewer inserted under the
        // sessions lock, so a session's task that is about to retire its
        // empty entry (it takes the same lock) either sees this viewer or
        // has already removed the entry this viewer then does not use.
        let (tx, rx) = mpsc::unbounded_channel();
        let (shared, fresh, id) = {
            let mut sessions = lock(&self.sessions);
            let (shared, fresh) = match sessions.get(session) {
                Some(shared) => (Arc::clone(shared), false),
                None => {
                    let shared = Arc::new(SessionViewers {
                        state: Mutex::new(SessionState {
                            viewers: BTreeMap::new(),
                            // Until the PTY's grid is seen, the default.
                            negotiator: GridNegotiator::new((80, 24), settle),
                            next_id: 0,
                        }),
                        changed: Notify::new(),
                    });
                    sessions.insert(session.to_string(), Arc::clone(&shared));
                    (shared, true)
                }
            };
            let mut state = lock(&shared.state);
            let id = state.next_id;
            state.next_id += 1;
            state.viewers.insert(
                id,
                Viewer {
                    report: None,
                    can_resize,
                    resizes: tx,
                },
            );
            drop(state);
            (shared, fresh, id)
        };
        if fresh {
            tokio::spawn(apply_settled(
                Arc::clone(self),
                session.to_string(),
                Arc::clone(&shared),
            ));
        }
        (
            Arc::new(ViewerHandle {
                session: shared,
                id,
            }),
            rx,
        )
    }
}

impl ViewerHandle {
    /// This viewer's report: its grid, whether it may type, whether it is
    /// active.
    pub fn report(&self, report: ViewerReport) {
        let mut state = lock(&self.session.state);
        if let Some(viewer) = state.viewers.get_mut(&self.id) {
            viewer.report = Some(report);
        }
        propose(&mut state);
        drop(state);
        self.session.changed.notify_one();
    }

    /// The session's grid as this viewer's stream says (a `PtyResize` going
    /// downstream): what the PTY has, whoever resized it.
    pub fn observe_grid(&self, grid: (u16, u16)) {
        let mut state = lock(&self.session.state);
        state.negotiator.observe(grid);
        // Someone else resized it (or this is the first grid seen): what the
        // viewers call for may now differ from what the PTY has.
        propose(&mut state);
        drop(state);
        self.session.changed.notify_one();
    }
}

impl Drop for ViewerHandle {
    fn drop(&mut self) {
        let mut state = lock(&self.session.state);
        state.viewers.remove(&self.id);
        propose(&mut state);
        drop(state);
        self.session.changed.notify_one();
    }
}

/// Propose the grid the current viewers call for.
fn propose(state: &mut SessionState) {
    let current = state.negotiator.applied();
    let target = effective_grid(
        state.viewers.values().filter_map(|v| v.report.as_ref()),
        current,
    );
    state.negotiator.propose(target, Instant::now());
}

/// Apply a session's grid once it settles, through one of the viewers that
/// may resize it; ends when the session has no viewers left.
async fn apply_settled(
    registry: Arc<TerminalViewers>,
    session: String,
    shared: Arc<SessionViewers>,
) {
    loop {
        let deadline = {
            // The sessions lock first, as `join` takes it, so an entry is
            // retired only while no viewer is joining it.
            let mut sessions = lock(&registry.sessions);
            let mut state = lock(&shared.state);
            if state.viewers.is_empty() {
                if sessions.get(&session).is_some_and(|s| Arc::ptr_eq(s, &shared)) {
                    sessions.remove(&session);
                }
                return;
            }
            drop(sessions);
            // Only a read-write connection can resize; the longest attached.
            let sender = state.viewers.values().find(|v| v.can_resize).map(|v| v.resizes.clone());
            match sender {
                Some(sender) => {
                    let before = state.negotiator.applied();
                    if let Some(grid) = state.negotiator.due(Instant::now()) {
                        if sender.send(grid).is_err() {
                            // Its connection is closing: the PTY still has the
                            // grid it had; ask again.
                            state.negotiator.observe(before);
                            propose(&mut state);
                        }
                    }
                    state.negotiator.next_deadline()
                }
                // No connection here may resize: wait for one to join, or for
                // a change, rather than for a deadline that has passed.
                None => None,
            }
        };
        match deadline {
            Some(deadline) => {
                let wait = deadline.saturating_duration_since(Instant::now());
                let _ = tokio::time::timeout(wait, shared.changed.notified()).await;
            }
            None => shared.changed.notified().await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SETTLE: Duration = Duration::from_millis(30);

    fn report(cols: u16, rows: u16, writable: bool, active: bool) -> ViewerReport {
        ViewerReport {
            grid: (cols, rows),
            writable,
            active,
        }
    }

    async fn resize_of(orders: &mut ResizeOrders) -> Option<(u16, u16)> {
        tokio::time::timeout(Duration::from_secs(2), orders.recv()).await.ok().flatten()
    }

    /// Two viewers of different sizes: the PTY takes the smaller grid; the
    /// smaller one goes inactive and the PTY grows back; it comes back and
    /// the PTY shrinks again; it leaves and the PTY grows back.
    #[tokio::test]
    async fn viewers_size_the_session_to_the_smallest_active_one() {
        let registry = Arc::new(TerminalViewers::default());
        let (large, mut large_orders) = registry.join_with_settle("s", true, SETTLE);
        let (small, _small_orders) = registry.join_with_settle("s", true, SETTLE);
        large.observe_grid((80, 24));
        large.report(report(200, 50, true, true));
        small.report(report(120, 40, true, true));
        assert_eq!(resize_of(&mut large_orders).await, Some((120, 40)));
        large.observe_grid((120, 40));

        small.report(report(120, 40, true, false));
        assert_eq!(resize_of(&mut large_orders).await, Some((200, 50)));
        large.observe_grid((200, 50));

        small.report(report(120, 40, true, true));
        assert_eq!(resize_of(&mut large_orders).await, Some((120, 40)));
        large.observe_grid((120, 40));

        drop(small);
        assert_eq!(resize_of(&mut large_orders).await, Some((200, 50)));
    }

    /// A read-only viewer does not size the session while a writer is
    /// active, and its connection is never asked to send a resize.
    #[tokio::test]
    async fn a_read_only_viewer_neither_sizes_nor_sends() {
        let registry = Arc::new(TerminalViewers::default());
        let (writer, mut writer_orders) = registry.join_with_settle("s", true, SETTLE);
        let (watcher, mut watcher_orders) = registry.join_with_settle("s", false, SETTLE);
        writer.observe_grid((80, 24));
        watcher.report(report(60, 20, false, true));
        writer.report(report(150, 45, true, true));
        assert_eq!(resize_of(&mut writer_orders).await, Some((150, 45)));
        assert_eq!(
            tokio::time::timeout(SETTLE * 4, watcher_orders.recv()).await.ok(),
            None,
            "the read-only connection sends nothing"
        );
    }

    /// The grid already applied by someone else is not sent again.
    #[tokio::test]
    async fn a_grid_the_session_already_has_is_not_sent() {
        let registry = Arc::new(TerminalViewers::default());
        let (viewer, mut orders) = registry.join_with_settle("s", true, SETTLE);
        viewer.observe_grid((100, 30));
        viewer.report(report(100, 30, true, true));
        assert_eq!(
            tokio::time::timeout(SETTLE * 4, orders.recv()).await.ok(),
            None
        );
    }
}
