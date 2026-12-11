// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The long-lived streams this daemon holds open on each server's connection,
//! by kind (`specs/Remote-Mode.md` §3.1, "Open streams").
//!
//! Every request to a server rides its pool's one HTTP/2 connection
//! ([`crate::server_pool`]), and a server bounds the streams a connection may
//! hold at once (a hyper server's default is 200). Long-lived streams — the
//! pool's own stream, the reverse stream, the lifecycle feed, elevated
//! sessions' event and PTY streams, relayed attachments' replies — occupy that
//! budget for as long as they are open. Once they fill it, every new request
//! waits for a slot until the daemon's request timeout resets it, and the
//! server closes the connection after enough resets: on 2026-12-09 that kept
//! gpu-server-002 offline for 40 minutes, and other devices' connections were
//! closed that way every 10 to 60 minutes.
//!
//! So each such stream is counted while it is open: the opener takes an
//! [`OpenStream`] from the pool's [`OpenStreams`] and keeps it with the
//! stream, and dropping it (the stream ended, was dropped or its task was
//! aborted) counts it down. The counts appear in each server's status row
//! (`open_streams`, `ah servers status --json`), and crossing
//! [`OPEN_STREAMS_WARN_AT`] on one server is a WARN naming every kind's count.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use tracing::{info, warn};

/// A kind of long-lived stream a daemon opens on a server's connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum UpstreamStreamKind {
    /// The pool's own stream ([`crate::server_pool`], `stream_path`), which
    /// keeps the connection open and feeds the tray.
    Pool,
    /// The reverse stream a server sends requests down
    /// ([`crate::direct_upstream`], the daemon channel).
    ReverseStream,
    /// The coarse session lifecycle feed ([`crate::lifecycle_sync`]).
    LifecycleFeed,
    /// A remote session's events relayed to a local fleet view
    /// ([`crate::fleet_sessions`]).
    FleetEvents,
    /// An elevated session's event stream ([`crate::adaptive_stream`]).
    ElevatedEvents,
    /// An elevated session's PTY stream ([`crate::adaptive_stream`]).
    ElevatedPty,
    /// A relayed attachment's reply, a request body streamed for the
    /// attachment's whole life ([`crate::direct_upstream`]).
    AttachReply,
}

impl UpstreamStreamKind {
    /// The kind's name in a status row and in the log.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pool => "pool",
            Self::ReverseStream => "reverse_stream",
            Self::LifecycleFeed => "lifecycle_feed",
            Self::FleetEvents => "fleet_events",
            Self::ElevatedEvents => "elevated_events",
            Self::ElevatedPty => "elevated_pty",
            Self::AttachReply => "attach_reply",
        }
    }
}

/// One server's open streams at which a WARN names them: three quarters of a
/// hyper server's default limit of 200 concurrent streams per connection
/// (<https://docs.rs/hyper/1/hyper/server/conn/http2/struct.Builder.html#method.max_concurrent_streams>),
/// so the log shows what fills the connection before new requests wait.
pub const OPEN_STREAMS_WARN_AT: u64 = 150;

/// The count a server's open streams must fall below before crossing
/// [`OPEN_STREAMS_WARN_AT`] again is reported again, so a count that hovers
/// at the threshold is one WARN, not one per stream.
pub const OPEN_STREAMS_REARM_BELOW: u64 = 100;

#[derive(Default)]
struct Table {
    counts: BTreeMap<String, BTreeMap<UpstreamStreamKind, u64>>,
    /// Servers whose count crossed the threshold and has not yet fallen below
    /// the re-arm level.
    warned: std::collections::BTreeSet<String>,
}

impl Table {
    fn total(&self, server: &str) -> u64 {
        self.counts.get(server).map_or(0, |kinds| kinds.values().sum())
    }
}

/// The open-stream counts of one pool's servers. Cloning shares them.
#[derive(Clone, Default)]
pub struct OpenStreams {
    table: Arc<Mutex<Table>>,
}

impl std::fmt::Debug for OpenStreams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenStreams").finish_non_exhaustive()
    }
}

impl OpenStreams {
    /// Count one stream of `kind` open on `server` until the returned guard
    /// is dropped. Keep the guard with the stream (for an event stream,
    /// `EventStream::holding`), so that no way the stream ends leaves it
    /// counted.
    pub fn open(&self, server: &str, kind: UpstreamStreamKind) -> OpenStream {
        let mut table = self.lock();
        *table.counts.entry(server.to_string()).or_default().entry(kind).or_insert(0) += 1;
        let total = table.total(server);
        if total >= OPEN_STREAMS_WARN_AT && table.warned.insert(server.to_string()) {
            let by_kind = describe(table.counts.get(server));
            warn!(
                event = "upstream_open_streams_high",
                server = %server,
                open_streams = total,
                by_kind = %by_kind,
                "this daemon holds {total} long-lived streams on one server's connection; \
                 a server limits a connection's concurrent streams (200 by default), and \
                 new requests wait once they are taken"
            );
        }
        OpenStream {
            streams: self.clone(),
            server: server.to_string(),
            kind,
        }
    }

    /// The streams open on `server`, by kind name; kinds with none open are
    /// left out.
    pub fn of(&self, server: &str) -> BTreeMap<String, u64> {
        self.lock()
            .counts
            .get(server)
            .map(|kinds| {
                kinds
                    .iter()
                    .filter(|(_, count)| **count > 0)
                    .map(|(kind, count)| (kind.as_str().to_string(), *count))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn close(&self, server: &str, kind: UpstreamStreamKind) {
        let mut table = self.lock();
        let Some(kinds) = table.counts.get_mut(server) else {
            return;
        };
        if let Some(count) = kinds.get_mut(&kind) {
            *count = count.saturating_sub(1);
        }
        kinds.retain(|_, count| *count > 0);
        if kinds.is_empty() {
            table.counts.remove(server);
        }
        let total = table.total(server);
        if total < OPEN_STREAMS_REARM_BELOW && table.warned.remove(server) {
            info!(
                event = "upstream_open_streams_normal",
                server = %server,
                open_streams = total,
                "this daemon's long-lived streams on the server are below {OPEN_STREAMS_REARM_BELOW} again"
            );
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Table> {
        // A panic while the table is held leaves the counts consistent (each
        // update is a single entry), so a poisoned lock is still used.
        self.table.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// `kind=count` pairs, in kind order.
fn describe(kinds: Option<&BTreeMap<UpstreamStreamKind, u64>>) -> String {
    kinds
        .into_iter()
        .flatten()
        .map(|(kind, count)| format!("{}={count}", kind.as_str()))
        .collect::<Vec<_>>()
        .join(" ")
}

/// One open stream, counted until it is dropped ([`OpenStreams::open`]).
#[must_use = "the stream is counted only while this guard is kept"]
pub struct OpenStream {
    streams: OpenStreams,
    server: String,
    kind: UpstreamStreamKind,
}

impl std::fmt::Debug for OpenStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenStream")
            .field("server", &self.server)
            .field("kind", &self.kind)
            .finish()
    }
}

impl Drop for OpenStream {
    fn drop(&mut self) {
        self.streams.close(&self.server, self.kind);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use UpstreamStreamKind::*;

    #[test]
    fn a_stream_is_counted_until_its_guard_drops() {
        let streams = OpenStreams::default();
        let feed = streams.open("hub", LifecycleFeed);
        let events = streams.open("hub", ElevatedEvents);
        let pty = streams.open("hub", ElevatedPty);
        let other = streams.open("other", Pool);
        assert_eq!(
            streams.of("hub"),
            BTreeMap::from([
                ("elevated_events".to_string(), 1),
                ("elevated_pty".to_string(), 1),
                ("lifecycle_feed".to_string(), 1),
            ])
        );
        drop((events, pty));
        assert_eq!(
            streams.of("hub"),
            BTreeMap::from([("lifecycle_feed".to_string(), 1)])
        );
        drop(feed);
        assert!(streams.of("hub").is_empty());
        assert_eq!(
            streams.of("other"),
            BTreeMap::from([("pool".to_string(), 1)])
        );
        drop(other);
        assert!(streams.lock().counts.is_empty(), "no empty entry is kept");
    }

    #[test]
    fn crossing_the_threshold_is_reported_once_until_the_count_falls_back() {
        let streams = OpenStreams::default();
        let mut held: Vec<_> = (0..OPEN_STREAMS_WARN_AT - 1)
            .map(|_| streams.open("hub", ElevatedPty))
            .collect();
        assert!(
            !streams.lock().warned.contains("hub"),
            "below the threshold"
        );
        held.push(streams.open("hub", AttachReply));
        assert!(streams.lock().warned.contains("hub"), "crossed it");
        // Hovering at the threshold does not re-arm it.
        held.pop();
        held.push(streams.open("hub", AttachReply));
        assert!(streams.lock().warned.contains("hub"));
        // Falling below the re-arm level does.
        held.truncate((OPEN_STREAMS_REARM_BELOW - 1) as usize);
        assert!(!streams.lock().warned.contains("hub"), "re-armed");
        assert_eq!(
            streams.of("hub")["elevated_pty"],
            OPEN_STREAMS_REARM_BELOW - 1
        );
    }
}
