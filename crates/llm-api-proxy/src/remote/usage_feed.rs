// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The remote proxy's usage records (`specs/LLM-Request-Capture.md`
//! LRC-AREQ1, "remote proxy").
//!
//! In remote mode the device's relay is a `CONNECT` tunnel: only this proxy
//! holds the plaintext of the session's requests. For every inference
//! request of a capture session it emits one usage record
//! ([`ah_rest_api_contract::SessionLlmUsageEvent`], no request or response
//! body) to the Agent Harbor server it verifies device tokens with (the
//! hub), which forwards it on the session's event stream; the device's
//! recorder reads it there. When a capture session is opened it also sends
//! an opening notice, so the hub serves the session's stream before its
//! first request completes.
//!
//! [`UsageForwarder`] is that sender: a bounded queue drained by one task
//! that posts what is queued to `POST /api/v1/llm-proxy/usage` with the
//! proxy's service token (which needs the `llm-usage:write` scope). It never
//! blocks or fails a request: a full queue drops the record and counts it,
//! and a refused or failed post is logged (the first refusal at warn level,
//! naming the scope) and dropped. A record lost here is not lost to the
//! session's figures for good: the device falls back to the agent's
//! transcript, marked partial.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use ah_rest_api_contract::{
    LLM_PROXY_USAGE_BATCH_MAX, LlmProxyUsageBatch, LlmProxyUsageItem, SessionLlmUsageEvent,
};
use futures::future::BoxFuture;
use tokio::sync::mpsc;

use super::capture::CaptureSessionRecord;

/// How many items wait for the server at most; more are dropped and
/// counted. A record is a few hundred bytes.
pub const USAGE_QUEUE_CAPACITY: usize = 4096;

/// Where a [`UsageForwarder`] posts its batches: the server, with the
/// proxy's service token (`super::ServerClient`), or a test's receiver.
pub trait UsagePoster: Send + Sync + fmt::Debug {
    /// Post one batch; the HTTP status the server answered.
    fn post<'a>(&'a self, batch: &'a LlmProxyUsageBatch) -> BoxFuture<'a, anyhow::Result<u16>>;
}

/// What emits the usage records of the requests a proxy serves.
pub trait UsageSink: Send + Sync {
    /// Queue one item; never blocks.
    fn emit(&self, item: LlmProxyUsageItem);
}

/// The item of a capture session's record (`record: None`: the session's
/// opening notice).
pub fn usage_item(
    session: &CaptureSessionRecord,
    record: Option<SessionLlmUsageEvent>,
) -> LlmProxyUsageItem {
    LlmProxyUsageItem {
        capture_session_id: session.capture_session_id.clone(),
        ah_session_id: session.ah_session_id.clone(),
        device_id: session.device_id.clone(),
        // The identity the proxy authenticated: the hub binds the session's
        // records to the user who issued this token.
        token_sha256: session.token_sha256.clone(),
        record,
    }
}

/// The queue and its sender task (see the module documentation).
pub struct UsageForwarder {
    queue: mpsc::Sender<LlmProxyUsageItem>,
    dropped: Arc<AtomicU64>,
}

impl fmt::Debug for UsageForwarder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UsageForwarder")
            .field("dropped", &self.dropped.load(Ordering::Relaxed))
            .finish()
    }
}

impl UsageForwarder {
    /// Start the sender task on the current runtime, posting to `poster`.
    pub fn start(poster: Arc<dyn UsagePoster>, capacity: usize) -> Arc<Self> {
        let (queue, mut receiver) = mpsc::channel::<LlmProxyUsageItem>(capacity.max(1));
        let dropped = Arc::new(AtomicU64::new(0));
        let refusal_logged = Arc::new(AtomicBool::new(false));
        tokio::spawn(async move {
            while let Some(first) = receiver.recv().await {
                // Live: the first item goes at once, with whatever queued
                // up behind it while the previous post was in flight.
                let mut items = vec![first];
                while items.len() < LLM_PROXY_USAGE_BATCH_MAX {
                    match receiver.try_recv() {
                        Ok(item) => items.push(item),
                        Err(_) => break,
                    }
                }
                let count = items.len();
                let batch = LlmProxyUsageBatch { items };
                match poster.post(&batch).await {
                    Ok(status) if (200..300).contains(&status) => {}
                    Ok(status @ (401 | 403)) => {
                        if !refusal_logged.swap(true, Ordering::Relaxed) {
                            tracing::warn!(
                                status,
                                "the Agent Harbor server refuses this proxy's usage records; \
                                 mint its service token with --scope llm-usage:write so \
                                 devices see their sessions' usage live"
                            );
                        }
                    }
                    Ok(status) => {
                        tracing::warn!(status, count, "the server did not take usage records")
                    }
                    Err(error) => {
                        tracing::warn!(%error, count, "posting usage records to the server failed")
                    }
                }
            }
        });
        Arc::new(Self { queue, dropped })
    }

    /// How many items were dropped because the queue was full.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

impl UsageSink for UsageForwarder {
    fn emit(&self, item: LlmProxyUsageItem) {
        if self.queue.try_send(item).is_err() {
            let dropped = self.dropped.fetch_add(1, Ordering::Relaxed) + 1;
            if dropped.is_power_of_two() {
                tracing::warn!(dropped, "usage record queue full; records dropped");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    //! The forwarder against a recording poster (a stand-in for the server:
    //! what is under test is the queue, batching and refusal handling, and
    //! the real server route has its own tests in `ah-rest-server`).

    use super::*;
    use std::sync::Mutex;

    #[derive(Debug, Default)]
    struct Recording {
        batches: Mutex<Vec<LlmProxyUsageBatch>>,
        status: u16,
    }

    impl UsagePoster for Recording {
        fn post<'a>(&'a self, batch: &'a LlmProxyUsageBatch) -> BoxFuture<'a, anyhow::Result<u16>> {
            Box::pin(async move {
                self.batches.lock().expect("lock").push(batch.clone());
                Ok(self.status)
            })
        }
    }

    fn item(id: &str) -> LlmProxyUsageItem {
        LlmProxyUsageItem {
            capture_session_id: "cs".into(),
            ah_session_id: "ses".into(),
            device_id: "dev".into(),
            token_sha256: "00".repeat(32),
            record: Some(SessionLlmUsageEvent {
                request_id: id.as_bytes().to_vec(),
                ..Default::default()
            }),
        }
    }

    #[tokio::test]
    async fn every_item_is_posted_once_in_order() {
        let poster = Arc::new(Recording {
            status: 200,
            ..Default::default()
        });
        let forwarder = UsageForwarder::start(poster.clone(), 16);
        for id in ["a", "b", "c"] {
            forwarder.emit(item(id));
        }
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let posted: Vec<String> = poster
                .batches
                .lock()
                .expect("lock")
                .iter()
                .flat_map(|batch| batch.items.iter())
                .filter_map(|item| item.record.as_ref())
                .map(|record| record.request_id_str().into_owned())
                .collect();
            if posted.len() == 3 {
                assert_eq!(posted, vec!["a", "b", "c"]);
                break;
            }
            assert!(tokio::time::Instant::now() < deadline, "posted {posted:?}");
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(forwarder.dropped(), 0);
    }

    #[tokio::test]
    async fn a_full_queue_drops_and_counts_without_blocking() {
        // A poster that never answers keeps the first item in flight.
        #[derive(Debug)]
        struct Stuck;
        impl UsagePoster for Stuck {
            fn post<'a>(
                &'a self,
                _batch: &'a LlmProxyUsageBatch,
            ) -> BoxFuture<'a, anyhow::Result<u16>> {
                Box::pin(futures::future::pending())
            }
        }
        let forwarder = UsageForwarder::start(Arc::new(Stuck), 2);
        forwarder.emit(item("in-flight"));
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        for id in ["q1", "q2", "over-1", "over-2"] {
            forwarder.emit(item(id));
        }
        assert_eq!(forwarder.dropped(), 2);
    }
}
