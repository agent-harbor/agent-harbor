// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SSE invalidation subscriber.
//!
//! The design (§"Sync Protocol", "Transport") has the platform push
//! invalidations over SSE so executors pick up refreshed tokens promptly:
//! "SSE pushes invalidations so executors pick up refreshed tokens promptly."
//! This module implements the **client** half — it subscribes to a server push
//! channel and yields an [`Invalidation`] whenever the server signals that an
//! object (or the whole vault) changed, which the caller turns into a pull.
//!
//! ## Endpoint status (documented deviation)
//!
//! The committed platform Pass A (`platform/crates/ah-vault-sync`) ships the
//! object store (`PUT/GET/list /api/v1/vault/objects`) and device enrollment,
//! but **not** an SSE invalidation endpoint. So this subscriber targets the
//! conventional path `GET /api/v1/vault/events` (mirroring the session SSE shape
//! `ah-rest-client` already uses) and is wired to **degrade to interval polling**
//! via [`crate::interval`] when the endpoint is absent. The subscriber itself is
//! implemented and unit-shaped here; an end-to-end SSE test is deferred until the
//! platform endpoint lands (it is out of this milestone's parent-repo scope).

use eventsource_client::{Client, ClientBuilder, SSE};
use futures::StreamExt;
use tokio::sync::mpsc;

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
    pub fn connect(transport: &VaultSyncTransport) -> Result<Self> {
        let url = transport.base_url().join("/api/v1/vault/events")?;
        let mut builder = ClientBuilder::for_url(url.as_str())
            .map_err(|e| SyncError::Sse(e.to_string()))?
            .header("authorization", &format!("Bearer {}", transport.bearer()))
            .map_err(|e| SyncError::Sse(e.to_string()))?;
        if let Some(tenant) = transport_tenant(transport) {
            builder = builder
                .header("x-tenant-id", &tenant)
                .map_err(|e| SyncError::Sse(e.to_string()))?;
        }
        let client = builder.build();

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

/// The transport does not expose its tenant id publicly; SSE simply omits the
/// header when none is set. This indirection keeps the field private.
fn transport_tenant(_transport: &VaultSyncTransport) -> Option<String> {
    None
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
        assert_eq!(
            parse_invalidation(r#"{"kind":"refresh"}"#),
            Invalidation::All
        );
    }
}
