// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The size of the session store's in-memory event cache (production
//! hotfix HF-mem, 0.6.18).
//!
//! `DatabaseSessionStore` keeps a session's events in memory: the order of
//! its appends, their numbering and the terminal-status check read them.
//! In 0.6.18 every read of a session's history added that whole history to
//! the cache, kept until the session was deleted, and the batch read cloned
//! the whole cache; the hub's resident memory grew by gigabytes an hour. A
//! read now refreshes only an entry that exists (a session appending, or
//! created in this process).
//!
//! The gauges `ah_hub_session_event_cache_sessions` and
//! `ah_hub_session_event_cache_events` show what the caches hold, over
//! every store of the process, sampled when the metrics are rendered.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, Weak};

use ah_rest_api_contract::SessionEvent;

/// A store's event cache: each session's events, in append order.
pub(crate) type EventCache = Arc<tokio::sync::RwLock<HashMap<String, Vec<SessionEvent>>>>;

static CACHES: LazyLock<Mutex<Vec<Weak<tokio::sync::RwLock<HashMap<String, Vec<SessionEvent>>>>>>> =
    LazyLock::new(Default::default);

/// A new, empty event cache, counted by the gauges while it lives.
pub(crate) fn new_cache() -> EventCache {
    let cache: EventCache = Arc::default();
    {
        let mut caches = CACHES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        caches.retain(|cache| cache.strong_count() > 0);
        caches.push(Arc::downgrade(&cache));
    }
    ah_hub_metrics::hub().collectors.register("session_event_cache", collect);
    cache
}

/// The sessions and events every live cache holds, or `None` while one of
/// them is being written (the gauges keep their last value then).
pub(crate) fn sizes() -> Option<(usize, usize)> {
    let caches: Vec<_> = CACHES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .filter_map(Weak::upgrade)
        .collect();
    let (mut sessions, mut events) = (0, 0);
    for cache in caches {
        let cache = cache.try_read().ok()?;
        sessions += cache.len();
        events += cache.values().map(Vec::len).sum::<usize>();
    }
    Some((sessions, events))
}

fn collect() {
    if let Some((sessions, events)) = sizes() {
        let hub = ah_hub_metrics::hub();
        hub.session_event_cache_sessions.with(&[]).set(sessions as f64);
        hub.session_event_cache_events.with(&[]).set(events as f64);
    }
}
