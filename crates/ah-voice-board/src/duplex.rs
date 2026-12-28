// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Half duplex (`specs/Voice-Apps.md` § Device classes, small boards):
//! without an echo canceller the endpoint does not listen while it plays
//! sound of its own.
//!
//! Whatever plays (a spoken line, the pairing code) holds a
//! [`PlaybackGuard`] for as long as it plays. While one is held, and for
//! [`RESUME_TAIL_FRAMES`] after the last is dropped, captured frames are
//! dropped before the VAD: they are never sent and never counted.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Frames still dropped after playback ends (260 ms), so the speaker's tail
/// is not heard.
pub const RESUME_TAIL_FRAMES: u32 = 13;

/// The shared playback state; cheap to clone.
#[derive(Debug, Clone, Default)]
pub struct HalfDuplex {
    playing: Arc<AtomicUsize>,
}

impl HalfDuplex {
    /// Mark playback as started until the guard is dropped.
    pub fn begin_playback(&self) -> PlaybackGuard {
        self.playing.fetch_add(1, Ordering::SeqCst);
        PlaybackGuard(self.clone())
    }

    /// Whether anything is playing.
    pub fn playing(&self) -> bool {
        self.playing.load(Ordering::SeqCst) > 0
    }
}

/// Held while sound plays.
#[derive(Debug)]
pub struct PlaybackGuard(HalfDuplex);

impl Drop for PlaybackGuard {
    fn drop(&mut self) {
        self.0.playing.fetch_sub(1, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playback_lasts_while_any_guard_is_held() {
        let d = HalfDuplex::default();
        assert!(!d.playing());
        let a = d.begin_playback();
        let b = d.clone().begin_playback();
        assert!(d.playing());
        drop(a);
        assert!(d.playing());
        drop(b);
        assert!(!d.playing());
    }
}
