// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! In-order release gate for item-scoped buffering.
//!
//! A byte stream cannot be reordered, so a frame is released only after every
//! earlier frame. Within that constraint, a frame is held only while an item
//! it carries is unresolved. Frames before the first eligible item, and frames
//! after an item is resolved, stream immediately; buffering is scoped to the
//! window between an item's first representation and its resolution rather
//! than to the whole response.
//!
//! "Resolved" is decided by the consumer: the M2b item transaction commits or
//! rolls back a completed item, and the configured failure policy disposes of
//! a failed one. The gate never inspects frame content.

use std::collections::{HashSet, VecDeque};

use crate::event::FrameRecord;
use crate::item::ItemRef;

/// Holds frames until every item they carry has been resolved.
#[derive(Debug, Default)]
pub struct ReleaseGate {
    held: VecDeque<FrameRecord>,
    resolved: HashSet<ItemRef>,
    held_bytes: u64,
}

impl ReleaseGate {
    /// An empty gate.
    pub fn new() -> Self {
        Self::default()
    }

    /// Admit the next frame in stream order; returns every frame that may be
    /// released now, in order.
    pub fn admit(&mut self, frame: FrameRecord) -> Vec<FrameRecord> {
        self.held_bytes += frame.raw.len() as u64;
        self.held.push_back(frame);
        self.drain()
    }

    /// Mark `item` resolved; returns every frame that may be released now.
    pub fn resolve(&mut self, item: ItemRef) -> Vec<FrameRecord> {
        self.resolved.insert(item);
        self.drain()
    }

    /// Frames currently held.
    pub fn held_frames(&self) -> usize {
        self.held.len()
    }

    /// Raw bytes currently held.
    pub fn held_bytes(&self) -> u64 {
        self.held_bytes
    }

    /// Every frame currently held, in stream order.
    pub(crate) fn held(&self) -> impl Iterator<Item = &FrameRecord> {
        self.held.iter()
    }

    /// Items blocking the head of the queue.
    pub fn blocking_items(&self) -> Vec<ItemRef> {
        self.held
            .front()
            .map(|frame| {
                frame
                    .carries
                    .iter()
                    .map(|carried| carried.item)
                    .filter(|item| !self.resolved.contains(item))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn drain(&mut self) -> Vec<FrameRecord> {
        let mut released = Vec::new();
        while let Some(front) = self.held.front() {
            if front.carries.iter().any(|carried| !self.resolved.contains(&carried.item)) {
                break;
            }
            if let Some(frame) = self.held.pop_front() {
                self.held_bytes -= frame.raw.len() as u64;
                released.push(frame);
            }
        }
        released
    }
}
