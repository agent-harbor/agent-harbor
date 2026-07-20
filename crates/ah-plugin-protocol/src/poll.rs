// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `poll` capability: a managed poll scheduler with **durable cursors**
//! (watermark resume) (X2).
//!
//! A plugin that polls an external source (a forge API, a CI system) should never
//! re-alert on items it already processed, even across a host restart. The host
//! owns a durable **cursor** per `(tenant, plugin, source)`: a high-water mark of
//! the last item timestamp consumed. Each poll only alerts on items strictly newer
//! than the watermark and then advances it. Because the cursor lives in a durable
//! store, a scheduler recreated after a crash reloads the same watermark and skips
//! everything already seen — **no duplicate alerts after restart**
//! (Plugin-Framework.md §"Host Capabilities").

use crate::capabilities::{CallContext, Capability, CapabilityBroker, CapabilityError, TenantId};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

/// A durable poll cursor: the watermark (unix seconds) of the newest item already
/// consumed for a `(tenant, plugin, source)` triple.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PollCursor {
    pub watermark: u64,
}

/// A durable store for poll cursors. The in-memory implementation shares its map
/// behind an `Arc`, so a scheduler recreated with the *same* store handle observes
/// the persisted watermark — the test's stand-in for a real durable backend (a DB
/// row) surviving a restart.
pub trait CursorStore: Send + Sync {
    fn load(&self, key: &str) -> Option<PollCursor>;
    fn save(&self, key: &str, cursor: PollCursor);
}

/// An in-memory, `Arc`-shared cursor store. Cloning the handle (or building a new
/// scheduler over the same handle) preserves persisted cursors across a simulated
/// restart.
#[derive(Debug, Clone, Default)]
pub struct InMemoryCursorStore {
    inner: Arc<Mutex<BTreeMap<String, PollCursor>>>,
}

impl InMemoryCursorStore {
    pub fn new() -> Self {
        Self::default()
    }
}

impl CursorStore for InMemoryCursorStore {
    fn load(&self, key: &str) -> Option<PollCursor> {
        self.inner.lock().expect("cursor store lock").get(key).copied()
    }
    fn save(&self, key: &str, cursor: PollCursor) {
        self.inner.lock().expect("cursor store lock").insert(key.to_string(), cursor);
    }
}

/// One item a poll source yields. `ts` is the ordering/watermark key; `id` and
/// `payload` identify the alert.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PollItem {
    pub id: String,
    pub ts: u64,
    pub payload: String,
}

/// A managed poll scheduler over a durable [`CursorStore`]. Constructing a fresh
/// scheduler over the same store models a host restart.
pub struct PollScheduler<S: CursorStore> {
    store: S,
}

impl<S: CursorStore> PollScheduler<S> {
    pub fn new(store: S) -> Self {
        Self { store }
    }

    /// The durable cursor key for a `(tenant, plugin, source)` triple.
    fn cursor_key(tenant: &TenantId, plugin: &str, source: &str) -> String {
        format!("{tenant}\u{1f}{plugin}\u{1f}{source}")
    }

    /// Run one poll tick. Authorizes the `poll` capability, loads the durable
    /// cursor, emits alerts **only** for items with `ts` strictly greater than the
    /// watermark (in ascending ts order), advances the watermark to the newest
    /// item seen, and persists it. Returns the alerts emitted this tick.
    ///
    /// Because the watermark is persisted, a scheduler rebuilt over the same store
    /// after a restart re-running the same source produces **no** alerts.
    pub fn poll_once(
        &self,
        broker: &CapabilityBroker,
        ctx: &CallContext,
        source_name: &str,
        items: &[PollItem],
    ) -> Result<Vec<PollItem>, CapabilityError> {
        broker.authorize(ctx, &Capability::Poll)?;
        // Poll cursors are tenant-keyed, so `authorize` denied any shared context.
        let Some(tenant) = ctx.tenant() else {
            return Ok(Vec::new());
        };
        let key = Self::cursor_key(tenant, &ctx.plugin, source_name);
        let cursor = self.store.load(&key).unwrap_or_default();

        let mut fresh: Vec<PollItem> =
            items.iter().filter(|it| it.ts > cursor.watermark).cloned().collect();
        fresh.sort_by(|a, b| a.ts.cmp(&b.ts).then_with(|| a.id.cmp(&b.id)));

        let new_watermark = fresh.iter().map(|it| it.ts).max().unwrap_or(cursor.watermark);
        if new_watermark != cursor.watermark {
            self.store.save(
                &key,
                PollCursor {
                    watermark: new_watermark,
                },
            );
        }
        Ok(fresh)
    }

    /// The current durable watermark for a source (diagnostics/tests).
    pub fn watermark(&self, ctx: &CallContext, source_name: &str) -> u64 {
        let Some(tenant) = ctx.tenant() else {
            return 0;
        };
        let key = Self::cursor_key(tenant, &ctx.plugin, source_name);
        self.store.load(&key).unwrap_or_default().watermark
    }
}
