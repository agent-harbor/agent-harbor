// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Clipboard clear-after-timeout for revealed secrets (SDS27, deliverable 2).
//!
//! `specs/Sensitive-Data-Sources.md` § "Display is disclosure": "Copying a
//! revealed value to the clipboard is audited, and the clipboard is cleared
//! after a timeout where the OS allows it."
//!
//! The audit of a copy is written by the data-access handler (a
//! [`super::audit::VERB_CLIPBOARD`] record that names the item and the byte
//! count, never the secret). This module is the **clear-after-timeout seam**:
//! the actual OS clipboard is a [`ClipboardSink`], so the per-platform
//! integration (and the fact that some platforms do not allow a programmatic
//! clear) lives behind one trait, and the timing logic — arm a clear, let a
//! newer copy supersede an older pending clear, fire only when due — is a plain
//! state machine tested here without touching a real system clipboard.
//!
//! What is landed: the timing logic and its contract against an in-memory
//! sink. What is outstanding (SDS27 Outstanding Tasks): the real per-OS sinks
//! that write to and clear the system clipboard, which belong in the GUI/TUI
//! processes that own a clipboard, not the headless daemon.

use std::fmt;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// The default time a revealed value stays on the clipboard before it is
/// cleared where the OS allows it.
pub const DEFAULT_CLEAR_AFTER: Duration = Duration::from_secs(45);

/// The OS clipboard, as a seam. A real implementation clears the system
/// clipboard; a platform that does not allow a programmatic clear reports so
/// through [`ClipboardSink::allows_clear`], and the copy is still audited.
pub trait ClipboardSink: Send + Sync + fmt::Debug {
    /// Clear the clipboard contents the copy placed there. Called at most once
    /// per armed copy, and only when the copy was not superseded by a newer
    /// one.
    fn clear(&self);

    /// Whether this platform allows a programmatic clear. When false, no clear
    /// is scheduled (the copy is still audited and the timeout is still
    /// reported to the UI, which may clear it itself).
    fn allows_clear(&self) -> bool {
        true
    }
}

impl<T: ClipboardSink + ?Sized> ClipboardSink for std::sync::Arc<T> {
    fn clear(&self) {
        (**self).clear();
    }
    fn allows_clear(&self) -> bool {
        (**self).allows_clear()
    }
}

/// A sink for a host whose clipboard this process cannot clear (the default in
/// the headless daemon, which owns no clipboard). It records nothing and
/// reports that no programmatic clear is possible.
#[derive(Debug, Default, Clone, Copy)]
pub struct UnavailableClipboard;

impl ClipboardSink for UnavailableClipboard {
    fn clear(&self) {}
    fn allows_clear(&self) -> bool {
        false
    }
}

/// The deadline an armed copy will be cleared at, with a generation so a newer
/// copy supersedes an older pending clear.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Armed {
    generation: u64,
    due_at: Instant,
}

/// The clipboard clear scheduler: tracks the latest armed copy so that only the
/// most recent one is cleared when its timeout elapses.
#[derive(Debug)]
pub struct ClipboardClears<S: ClipboardSink> {
    sink: S,
    timeout: Duration,
    state: Mutex<ClearState>,
}

#[derive(Debug, Default)]
struct ClearState {
    next_generation: u64,
    armed: Option<Armed>,
}

/// What arming a copy scheduled: the generation to fire with, and when, or that
/// no clear will happen because the platform does not allow it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scheduled {
    /// Fire `clear_if_due` with this generation at `due_at`.
    Clear { generation: u64, due_at: Instant },
    /// The platform does not allow a programmatic clear; nothing is scheduled.
    NotSupported,
}

impl<S: ClipboardSink> ClipboardClears<S> {
    /// A scheduler clearing through `sink` after `timeout`.
    pub fn new(sink: S, timeout: Duration) -> Self {
        Self {
            sink,
            timeout,
            state: Mutex::new(ClearState::default()),
        }
    }

    /// How long after a copy the clipboard is cleared.
    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    /// Whether the sink can clear the clipboard on this host.
    pub fn allows_clear(&self) -> bool {
        self.sink.allows_clear()
    }

    /// Arm a clear for a copy made at `now`. A later copy supersedes an earlier
    /// pending clear, so only the most recent revealed value is ever on the
    /// clipboard when the timeout fires. Returns what was scheduled.
    pub fn arm(&self, now: Instant) -> Scheduled {
        if !self.sink.allows_clear() {
            return Scheduled::NotSupported;
        }
        let Ok(mut state) = self.state.lock() else {
            return Scheduled::NotSupported;
        };
        let generation = state.next_generation;
        state.next_generation = state.next_generation.wrapping_add(1);
        let due_at = now + self.timeout;
        state.armed = Some(Armed { generation, due_at });
        Scheduled::Clear { generation, due_at }
    }

    /// Fire the clear for `generation` if it is still the armed copy and its
    /// deadline has passed at `now`. Returns whether the clipboard was cleared.
    /// A no-op when a newer copy superseded this one, or the deadline has not
    /// arrived, or the copy was already cleared.
    pub fn clear_if_due(&self, generation: u64, now: Instant) -> bool {
        let Ok(mut state) = self.state.lock() else {
            return false;
        };
        match state.armed {
            Some(armed) if armed.generation == generation && now >= armed.due_at => {
                state.armed = None;
            }
            _ => return false,
        }
        // Release the lock before touching the sink, which may block.
        drop(state);
        self.sink.clear();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// An in-memory clipboard that counts clears. Mock justification: the real
    /// system clipboard cannot be observed deterministically in a unit test and
    /// belongs to the GUI/TUI process, not the daemon; what is under test is the
    /// scheduler's timing and supersede logic, which is pure.
    #[derive(Debug, Default)]
    struct CountingClipboard {
        cleared: AtomicUsize,
    }

    impl ClipboardSink for CountingClipboard {
        fn clear(&self) {
            self.cleared.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn a_clear_fires_only_after_the_timeout() {
        let sink = Arc::new(CountingClipboard::default());
        let clears = ClipboardClears::new(Arc::clone(&sink), Duration::from_secs(30));
        let now = Instant::now();
        let Scheduled::Clear { generation, due_at } = clears.arm(now) else {
            panic!("a clear is scheduled when the sink allows it");
        };
        assert_eq!(due_at, now + Duration::from_secs(30));
        // Before the deadline: nothing is cleared.
        assert!(!clears.clear_if_due(generation, now + Duration::from_secs(29)));
        assert_eq!(sink.cleared.load(Ordering::SeqCst), 0);
        // At the deadline: cleared once.
        assert!(clears.clear_if_due(generation, now + Duration::from_secs(30)));
        assert_eq!(sink.cleared.load(Ordering::SeqCst), 1);
        // A second fire of the same generation does nothing (already cleared).
        assert!(!clears.clear_if_due(generation, now + Duration::from_secs(31)));
        assert_eq!(sink.cleared.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_newer_copy_supersedes_an_older_pending_clear() {
        let sink = Arc::new(CountingClipboard::default());
        let clears = ClipboardClears::new(Arc::clone(&sink), Duration::from_secs(30));
        let now = Instant::now();
        let Scheduled::Clear {
            generation: first, ..
        } = clears.arm(now)
        else {
            panic!("scheduled");
        };
        // A second copy a moment later re-arms the clipboard.
        let Scheduled::Clear {
            generation: second,
            due_at: second_due,
        } = clears.arm(now + Duration::from_secs(5))
        else {
            panic!("scheduled");
        };
        assert_ne!(first, second);
        // The first copy's clear no longer fires: the clipboard now holds the
        // second value, which must live its full timeout.
        assert!(!clears.clear_if_due(first, now + Duration::from_secs(30)));
        assert_eq!(sink.cleared.load(Ordering::SeqCst), 0, "not cleared early");
        // The second copy's clear fires at its own, later deadline.
        assert!(clears.clear_if_due(second, second_due));
        assert_eq!(sink.cleared.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_platform_without_a_programmatic_clear_schedules_nothing() {
        let clears = ClipboardClears::new(UnavailableClipboard, DEFAULT_CLEAR_AFTER);
        assert!(!clears.allows_clear());
        assert_eq!(clears.arm(Instant::now()), Scheduled::NotSupported);
    }
}
