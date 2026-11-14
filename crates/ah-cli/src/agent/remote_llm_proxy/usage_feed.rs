// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The hub's feed of the remote proxy's usage records for a recorded
//! remote-mode launch (`specs/LLM-Request-Capture.md` LRC-AREQ1, "remote
//! proxy"): the remote proxy posts one record per request to the server that
//! vouches for it (the hub), which forwards it on the session's event stream
//! (`GET /api/v1/sessions/{id}/events`, as `llm_usage` events). The recorder
//! reads them through [`ah_tui::live_usage_feed::RemoteUsageSource`].
//!
//! The stream is read with the launch's own credential for that server, and
//! reconnected with a backoff while the recorder wants it: the hub serves
//! the session only once the proxy announced its capture session, and a hub
//! restart ends the stream. Only records the remote proxy produced are passed
//! on; the hub's copy of what the device itself uploaded is not.

use std::time::Duration;

use ah_llm_usage::UsageSource;
use ah_rest_api_contract::{SessionEvent, SessionLlmUsageEvent};
use ah_rest_client::RestClient;
use futures_util::StreamExt as _;
use futures_util::stream::BoxStream;

/// The first wait before reconnecting, doubled up to [`MAX_BACKOFF`].
const FIRST_BACKOFF: Duration = Duration::from_millis(250);
/// The longest wait before reconnecting. Short: until the launch's capture
/// session is announced the hub refuses the stream, and a launch that opens
/// its capture session after the recorder started (the REST executor's
/// `ah agent start`) must be connected within moments of its first request,
/// or its records reach the recorder only when the session ends; a refused
/// attempt costs the hub one lookup.
const MAX_BACKOFF: Duration = Duration::from_secs(2);

/// [`ah_tui::live_usage_feed::RemoteUsageSource`] over the hub's session
/// event stream.
pub struct HubUsageSource {
    client: RestClient,
}

impl HubUsageSource {
    /// A source reading the hub `client` reaches, with its credential.
    pub fn new(client: RestClient) -> Self {
        Self { client }
    }
}

/// Whether `record` is the remote proxy's, or the hub's gap marker for its
/// stream of them (records were lost on the way; the figures are partial).
fn from_remote_proxy(record: &SessionLlmUsageEvent) -> bool {
    matches!(
        UsageSource::from_wire(&String::from_utf8_lossy(&record.source)),
        UsageSource::RemoteProxy | UsageSource::Gap
    )
}

impl ah_tui::live_usage_feed::RemoteUsageSource for HubUsageSource {
    fn records(&self, session_id: String) -> BoxStream<'static, SessionLlmUsageEvent> {
        let client = self.client.clone();
        let (tx, rx) = tokio::sync::mpsc::channel::<SessionLlmUsageEvent>(1024);
        tokio::spawn(async move {
            let mut backoff = FIRST_BACKOFF;
            while !tx.is_closed() {
                match client.stream_session_events(&session_id).await {
                    Ok(mut events) => {
                        while let Some(event) = events.next().await {
                            match event {
                                Ok(SessionEvent::LlmUsage(record))
                                    if from_remote_proxy(&record) =>
                                {
                                    // A record arrived: the hub serves the
                                    // session, so a later drop reconnects fast.
                                    backoff = FIRST_BACKOFF;
                                    if tx.send(record).await.is_err() {
                                        return;
                                    }
                                }
                                Ok(_) => {}
                                Err(error) => {
                                    tracing::debug!(%error, "hub usage stream ended");
                                    break;
                                }
                            }
                        }
                    }
                    // Not served yet (the proxy has not announced the
                    // capture session) or the hub cannot be reached.
                    Err(error) => tracing::debug!(%error, "hub usage stream not available"),
                }
                tokio::select! {
                    () = tokio::time::sleep(backoff) => {}
                    () = tx.closed() => return,
                }
                backoff = (backoff * 2).min(MAX_BACKOFF);
            }
        });
        futures_util::stream::unfold(
            rx,
            |mut rx: tokio::sync::mpsc::Receiver<SessionLlmUsageEvent>| async move {
                rx.recv().await.map(|record| (record, rx))
            },
        )
        .boxed()
    }
}
