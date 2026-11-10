// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The mark of a runner that is stopping its agent to be replaced
//! (`specs/Live-Upgrades.md` § Stop and resume, step 3): "the agent's exit
//! after `RunnerReplacing` is **not** the session's exit".
//!
//! The runner's upgrade driver [`HandoverSignal::arm`]s it before it types the
//! agent's quit. The recorder reads it when the agent's process ends: an armed
//! signal makes that end the hand-over, so the recorder tells no follower the
//! session ended, closes the recording and releases the session socket without
//! removing it, for the successor to bind.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Shared between the upgrade driver and the recorder.
#[derive(Debug, Default)]
pub struct HandoverSignal {
    armed: AtomicBool,
}

impl HandoverSignal {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// The agent's next exit is the hand-over.
    pub fn arm(&self) {
        self.armed.store(true, Ordering::SeqCst);
    }

    /// Whether the agent's exit is the hand-over.
    pub fn is_armed(&self) -> bool {
        self.armed.load(Ordering::SeqCst)
    }
}
