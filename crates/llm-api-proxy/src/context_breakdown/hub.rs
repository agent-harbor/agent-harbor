// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! How the remote proxy answers the hub's asks for a context breakdown
//! (`specs/LLM-Request-Capture.md` LRC-AREQ4, "Carrier and authorization";
//! `specs/REST-Service/API.md` § "Remote LLM Proxy").
//!
//! The proxy holds no inbound channel from the hub. [`ContextAskPoller`]
//! long-polls `GET /api/v1/llm-proxy/context-requests` with the proxy's
//! service token (scope `llm-usage:write`), computes each ask it is handed
//! with the [`ContextHolder`], and posts the answer to `POST
//! /api/v1/llm-proxy/context-requests/{id}`. It never blocks or delays a
//! request the proxy serves: it runs on its own task, an ask is answered on a
//! task of its own, and a hub that is down, refuses the token or predates the
//! route is waited out with a backoff.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ah_rest_api_contract::{
    LLM_PROXY_CONTEXT_WAIT_MAX_SECS, LlmProxyContextAnswer, LlmProxyContextError,
    LlmProxyContextRequest,
};
use futures::future::BoxFuture;

use super::holder::{ContextAsk, ContextFailure, ContextHolder};

/// How long one poll asks the hub to hold it.
pub const POLL_WAIT_SECS: u64 = 25;
const _: () = assert!(POLL_WAIT_SECS <= LLM_PROXY_CONTEXT_WAIT_MAX_SECS);

/// What a poll of the hub returned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PollOutcome {
    /// Asks (possibly none: the wait elapsed).
    Requests(Vec<LlmProxyContextRequest>),
    /// The hub refused the proxy's token (`401`/`403`: the service token lacks
    /// the `llm-usage:write` scope).
    Refused(u16),
    /// The hub has no such route (`404`/`405`: a hub that predates it).
    Unsupported(u16),
}

/// Where a [`ContextAskPoller`] polls and posts: the hub, with the proxy's
/// service token (`super::super::remote::ServerClient`), or a test's stand-in.
pub trait ContextAskSource: Send + Sync + fmt::Debug {
    /// Long-poll for asks, waiting up to `wait_secs`.
    fn poll(&self, wait_secs: u64) -> BoxFuture<'_, anyhow::Result<PollOutcome>>;

    /// Post the answer to ask `id`; the HTTP status the hub answered.
    fn answer<'a>(
        &'a self,
        id: &'a str,
        answer: &'a LlmProxyContextAnswer,
    ) -> BoxFuture<'a, anyhow::Result<u16>>;
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// The wire answer for what the holder answered: the breakdown as the
/// contract's type (the holder's wire-free type and the contract's agree
/// field for field; a mismatch is a holder error, never a malformed answer),
/// or the error the failure stands for.
pub fn answer_of(
    result: Result<ah_llm_cost::context_breakdown::ContextBreakdown, ContextFailure>,
) -> LlmProxyContextAnswer {
    let error = |code: &str, reason: Option<&str>, latest: Option<String>| LlmProxyContextAnswer {
        result: None,
        error: Some(LlmProxyContextError {
            code: code.to_string(),
            reason: reason.map(str::to_string),
            latest_request_id: latest,
        }),
    };
    match result {
        Ok(breakdown) => match serde_json::to_value(&breakdown)
            .and_then(serde_json::from_value::<ah_rest_api_contract::ContextBreakdown>)
        {
            Ok(result) => LlmProxyContextAnswer {
                result: Some(result),
                error: None,
            },
            Err(_) => error("holder_error", None, None),
        },
        Err(ContextFailure::Superseded { latest_request_id }) => {
            error("request_superseded", None, Some(latest_request_id))
        }
        Err(ContextFailure::BodyUnavailable(reason)) => {
            error("body_unavailable", Some(reason.as_str()), None)
        }
        Err(ContextFailure::Unparseable) => error("unparseable_body", None, None),
        Err(ContextFailure::HolderError(_)) => error("holder_error", None, None),
    }
}

/// Answer one ask: the holder's answer, as the wire answer.
pub async fn answer_ask(
    holder: &ContextHolder,
    ask: &LlmProxyContextRequest,
) -> LlmProxyContextAnswer {
    answer_of(
        holder
            .answer(&ContextAsk {
                session: ask.capture_session_id.clone(),
                ah_session_id: ask.ah_session_id.clone(),
                request_id: ask.request_id.clone(),
                refresh: ask.refresh,
            })
            .await,
    )
}

/// The poll loop. See the module documentation.
pub struct ContextAskPoller;

impl ContextAskPoller {
    /// Start polling `source` on the current runtime, answering with `holder`.
    ///
    /// `ended` says whether a capture session has ended (closed, or past its
    /// idle or age limit while nothing touched it): the holder then drops its
    /// bodies before answering, so the ask is answered `session_ended`.
    pub fn start(
        holder: Arc<ContextHolder>,
        source: Arc<dyn ContextAskSource>,
        ended: Arc<dyn Fn(&str) -> bool + Send + Sync>,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            let refusal_logged = AtomicBool::new(false);
            let unsupported_logged = AtomicBool::new(false);
            let mut backoff = Duration::from_secs(1);
            loop {
                let started = tokio::time::Instant::now();
                match source.poll(POLL_WAIT_SECS).await {
                    Ok(PollOutcome::Requests(asks)) => {
                        backoff = Duration::from_secs(1);
                        let empty = asks.is_empty();
                        for ask in asks {
                            let (holder, source) = (Arc::clone(&holder), Arc::clone(&source));
                            let ended = Arc::clone(&ended);
                            tokio::spawn(async move {
                                // An ask past its deadline is not answered: the
                                // hub already told its caller.
                                if now_ms() > ask.deadline_ms {
                                    return;
                                }
                                if ended(&ask.capture_session_id) {
                                    holder.end_session(&ask.capture_session_id);
                                }
                                let answer = answer_ask(&holder, &ask).await;
                                match source.answer(&ask.id, &answer).await {
                                    // One line per answered ask, no word of the request:
                                    // the end-to-end test counts them to show that an
                                    // unauthorized caller's ask never reached the proxy.
                                    Ok(status) if (200..300).contains(&status) => {
                                        tracing::info!(target: "ah::context_breakdown", "answered a context breakdown ask")
                                    }
                                    Ok(status) => tracing::warn!(
                                        status,
                                        "the hub did not take a context breakdown answer"
                                    ),
                                    Err(error) => {
                                        tracing::warn!(%error, "posting a context breakdown answer failed")
                                    }
                                }
                            });
                        }
                        // A hub that returned an empty poll at once (it ignored
                        // the wait) must not be polled in a hot loop.
                        if empty && started.elapsed() < Duration::from_millis(500) {
                            tokio::time::sleep(Duration::from_millis(500)).await;
                        }
                    }
                    Ok(PollOutcome::Refused(status)) => {
                        if !refusal_logged.swap(true, Ordering::Relaxed) {
                            tracing::warn!(
                                status,
                                "the Agent Harbor server refuses this proxy's context breakdown polls; mint its \
                                 service token with --scope llm-usage:write so devices can see their sessions' \
                                 context breakdown"
                            );
                        }
                        tokio::time::sleep(Duration::from_secs(60)).await;
                    }
                    Ok(PollOutcome::Unsupported(status)) => {
                        if !unsupported_logged.swap(true, Ordering::Relaxed) {
                            tracing::info!(
                                status,
                                "the Agent Harbor server has no context breakdown route (an older server); not polling"
                            );
                        }
                        tokio::time::sleep(Duration::from_secs(300)).await;
                    }
                    Err(error) => {
                        tracing::warn!(%error, "polling the Agent Harbor server for context breakdown asks failed");
                        tokio::time::sleep(backoff).await;
                        backoff = (backoff * 2).min(Duration::from_secs(30));
                    }
                }
            }
        })
    }
}
