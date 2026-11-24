// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SSE invalidation subscriber + pull driver.
//!
//! The design (§"Sync Protocol", "Transport") has the platform push
//! invalidations over SSE so executors pick up refreshed tokens promptly:
//! "SSE pushes invalidations so executors pick up refreshed tokens promptly."
//! This module implements the **client** half:
//!
//! - [`InvalidationStream`] subscribes to `GET /api/v1/vault/events` (the
//!   endpoint shipped by the platform `ah-vault-sync` crate in milestone M14)
//!   and yields an [`Invalidation`] whenever the server signals that an object
//!   (or the whole vault) changed.
//! - [`subscribe_and_pull`] is the driver the daemon / a logged-in host uses: it
//!   connects, turns every invalidation into a `pull` (via a caller-supplied
//!   closure), and **reconnects with exponential backoff** when the stream
//!   drops, until a cancel signal flips. The underlying
//!   [`eventsource_client`] client also reconnects internally for retryable
//!   stream errors; [`subscribe_and_pull`] adds the outer backoff loop so a hard
//!   disconnect (or a server restart) is recovered from without the caller
//!   having to re-subscribe.
//!
//! ## Event shape
//!
//! The platform emits a small JSON object per invalidation —
//! `{"objectId":"…","version":N,"kind":"object|device"}` — and **never**
//! ciphertext. [`parse_invalidation`] maps a payload carrying `objectId` to
//! [`Invalidation::Object`]; anything else (a keep-alive, a coarse "vault
//! changed" hint, or a `lagged` marker) maps to [`Invalidation::All`], which the
//! driver turns into a full pull. Either way the client re-pulls and decrypts
//! locally, preserving the zero-knowledge guarantee.

use std::future::Future;
use std::time::Duration;

use eventsource_client::{Client, ClientBuilder, ReconnectOptions, SSE};
use futures::StreamExt;
use tokio::sync::{mpsc, watch};
use tracing::{debug, warn};

use crate::error::{Result, SyncError};
use crate::transport::VaultSyncTransport;

/// A server invalidation signal: either a specific object changed or a coarse
/// "something changed, re-pull" hint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Invalidation {
    /// A specific object id should be re-pulled.
    Object(String),
    /// The vault changed; the caller should run a full pull.
    All,
}

/// Backoff bounds for the [`subscribe_and_pull`] outer reconnect loop.
const RECONNECT_DELAY_INITIAL: Duration = Duration::from_millis(500);
const RECONNECT_DELAY_MAX: Duration = Duration::from_secs(30);
const RECONNECT_BACKOFF_FACTOR: u32 = 2;

/// A live SSE invalidation subscription. Dropping it aborts the background task.
pub struct InvalidationStream {
    receiver: mpsc::Receiver<Result<Invalidation>>,
    _handle: tokio::task::JoinHandle<()>,
}

impl InvalidationStream {
    /// Subscribe to `GET /api/v1/vault/events` on the transport's server,
    /// authenticated with the same bearer token. Each `data:` line is parsed as
    /// an [`Invalidation`] (`{"objectId":"…"}` for a single object, anything
    /// else as [`Invalidation::All`]).
    ///
    /// The underlying client is configured to reconnect internally for
    /// retryable stream errors; a terminal error is surfaced as one `Err` item
    /// (after which the channel closes) so a caller running its own outer
    /// reconnect loop (see [`subscribe_and_pull`]) can re-subscribe.
    pub fn connect(transport: &VaultSyncTransport) -> Result<Self> {
        let url = transport.base_url().join("/api/v1/vault/events")?;
        let mut builder = ClientBuilder::for_url(url.as_str())
            .map_err(|e| SyncError::Sse(e.to_string()))?
            .header("authorization", &format!("Bearer {}", transport.bearer()))
            .map_err(|e| SyncError::Sse(e.to_string()))?;
        if let Some(tenant) = transport.org_id() {
            builder = builder
                .header("x-tenant-id", tenant)
                .map_err(|e| SyncError::Sse(e.to_string()))?;
        }
        let builder = builder.reconnect(
            ReconnectOptions::reconnect(true)
                .retry_initial(false)
                .delay(RECONNECT_DELAY_INITIAL)
                .backoff_factor(RECONNECT_BACKOFF_FACTOR)
                .delay_max(RECONNECT_DELAY_MAX)
                .build(),
        );
        // Connect through the shared connector so a hub whose catalog entry
        // names a `ca_cert_file` (an internal CA) is trusted.
        let client =
            builder.build_with_conn(ah_rest_client::sse::session_event_connector(url.as_str()));

        let (tx, rx) = mpsc::channel(32);
        let handle = tokio::spawn(async move {
            let mut stream = client.stream();
            while let Some(event) = stream.next().await {
                match event {
                    Ok(SSE::Connected(_)) | Ok(SSE::Comment(_)) => {}
                    Ok(SSE::Event(ev)) => {
                        let inv = parse_invalidation(&ev.data);
                        if tx.send(Ok(inv)).await.is_err() {
                            break;
                        }
                    }
                    Err(err) => {
                        let _ = tx.send(Err(SyncError::Sse(err.to_string()))).await;
                        break;
                    }
                }
            }
        });

        Ok(Self {
            receiver: rx,
            _handle: handle,
        })
    }

    /// Await the next invalidation, or `None` when the stream ends.
    pub async fn next(&mut self) -> Option<Result<Invalidation>> {
        self.receiver.recv().await
    }
}

/// Subscribe to the platform invalidation stream and run `on_invalidation` for
/// every event, reconnecting with exponential backoff when the stream drops,
/// until `cancel` flips to `true`.
///
/// This is the seam the daemon (and `ah login`'s long-running session) use to
/// pick up refreshed tokens promptly: the caller supplies a closure that, given
/// the [`Invalidation`], performs a `pull` (typically
/// `client.sync_once(&mut vault, SyncDirection::Pull)` for the matching object,
/// or a full pull for [`Invalidation::All`]). Returns the number of
/// invalidations dispatched.
///
/// Reconnect/backoff: each successful event resets the backoff to the initial
/// delay; a stream end/error sleeps `delay` (capped at [`RECONNECT_DELAY_MAX`],
/// doubling each consecutive failure) before re-subscribing — unless `cancel`
/// fires first, in which case the loop exits cleanly.
pub async fn subscribe_and_pull<F, Fut>(
    transport: &VaultSyncTransport,
    mut on_invalidation: F,
    mut cancel: watch::Receiver<bool>,
) -> usize
where
    F: FnMut(Invalidation) -> Fut,
    Fut: Future<Output = ()>,
{
    let mut dispatched = 0usize;
    let mut backoff = RECONNECT_DELAY_INITIAL;

    loop {
        if *cancel.borrow() {
            break;
        }

        // (Re)subscribe. A connect failure is treated like a stream drop:
        // backoff and retry (unless cancelled).
        let mut stream = match InvalidationStream::connect(transport) {
            Ok(s) => s,
            Err(err) => {
                warn!(error = %err, "vault-sync SSE: connect failed; backing off");
                if sleep_or_cancel(backoff, &mut cancel).await {
                    break;
                }
                backoff = next_backoff(backoff);
                continue;
            }
        };

        // Drain events until the stream ends or we are cancelled.
        loop {
            tokio::select! {
                changed = cancel.changed() => {
                    if changed.is_err() || *cancel.borrow() {
                        return dispatched;
                    }
                }
                next = stream.next() => {
                    match next {
                        Some(Ok(inv)) => {
                            backoff = RECONNECT_DELAY_INITIAL; // healthy stream
                            on_invalidation(inv).await;
                            dispatched += 1;
                        }
                        Some(Err(err)) => {
                            debug!(error = %err, "vault-sync SSE: stream error; will reconnect");
                            break;
                        }
                        None => {
                            debug!("vault-sync SSE: stream ended; will reconnect");
                            break;
                        }
                    }
                }
            }
        }

        if *cancel.borrow() {
            break;
        }
        if sleep_or_cancel(backoff, &mut cancel).await {
            break;
        }
        backoff = next_backoff(backoff);
    }

    dispatched
}

/// Sleep for `delay` or return early if `cancel` flips. Returns `true` if the
/// sleep was cut short by a cancel (so the caller should stop).
async fn sleep_or_cancel(delay: Duration, cancel: &mut watch::Receiver<bool>) -> bool {
    tokio::select! {
        _ = tokio::time::sleep(delay) => false,
        changed = cancel.changed() => changed.is_err() || *cancel.borrow(),
    }
}

/// Next backoff value: double, capped at the max.
fn next_backoff(current: Duration) -> Duration {
    (current * RECONNECT_BACKOFF_FACTOR).min(RECONNECT_DELAY_MAX)
}

/// Parse an SSE `data` payload into an [`Invalidation`]. A JSON object carrying
/// `objectId` targets that object; everything else is a coarse re-pull hint.
fn parse_invalidation(data: &str) -> Invalidation {
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(data) {
        if let Some(id) = value.get("objectId").and_then(|v| v.as_str()) {
            return Invalidation::Object(id.to_string());
        }
    }
    Invalidation::All
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_object_and_all_invalidations() {
        assert_eq!(
            parse_invalidation(r#"{"objectId":"acct_work_codex"}"#),
            Invalidation::Object("acct_work_codex".to_string())
        );
        assert_eq!(parse_invalidation("ping"), Invalidation::All);
        assert_eq!(parse_invalidation("lagged"), Invalidation::All);
        assert_eq!(
            parse_invalidation(r#"{"objectId":"cred-github","version":2,"kind":"object"}"#),
            Invalidation::Object("cred-github".to_string())
        );
        assert_eq!(
            parse_invalidation(r#"{"kind":"refresh"}"#),
            Invalidation::All
        );
    }

    #[test]
    fn backoff_doubles_and_caps() {
        let mut d = RECONNECT_DELAY_INITIAL;
        d = next_backoff(d);
        assert_eq!(d, RECONNECT_DELAY_INITIAL * RECONNECT_BACKOFF_FACTOR);
        // Eventually saturates at the max.
        for _ in 0..20 {
            d = next_backoff(d);
        }
        assert_eq!(d, RECONNECT_DELAY_MAX);
    }
}
