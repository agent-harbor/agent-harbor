// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The live recorder's ask of a local capture for the context breakdown
//! (`specs/LLM-Request-Capture.md` LRC-AREQ4, "Carrier and authorization").
//!
//! A local-MITM session's request bodies are held by the capture process the
//! recorder launched around the agent, which serves an owner-only channel at a
//! path derived from the session id ([`ah_context_channel`]). The recorder runs
//! on the same host as the capture and as the user's daemon, so its popup asks
//! the channel directly, which is what the daemon's `GET
//! /api/v1/sessions/{id}/context-breakdown` forwards to as well; the answer is
//! the same summary (counts, labels, paths and ranges, never request text).

use std::sync::Arc;
use std::time::Duration;

use ah_context_channel::{LocalAsk, LocalAskError, ask, socket_path};
use ah_rest_api_contract::{ContextBreakdown, ContextBreakdownErrorCode};
use futures::future::BoxFuture;

use crate::view_model::context_endpoint::{
    ContextAsk, ContextBreakdownSource, ContextEndpointError,
};

/// The context-breakdown source of a recording's viewer (LRC-AREQ4): the hub
/// for a remote-proxy launch (the remote feed answers for its session), the
/// local capture's channel otherwise. `None` for a recording without a session.
pub fn breakdown_source_for_recording(
    session_id: Option<&str>,
    remote_usage: Option<&crate::live_usage_feed::RemoteUsageFeed>,
) -> Option<Arc<dyn ContextBreakdownSource>> {
    let session_id = session_id?.to_string();
    match remote_usage {
        Some(feed) => feed.0.context_source(session_id),
        None => Some(LocalContextSource::for_session(session_id)),
    }
}

/// How long the viewer waits for the capture process (the holder stops
/// counting at 30 seconds).
const ASK_TIMEOUT: Duration = Duration::from_secs(60);

/// The breakdown of the local capture serving Agent Harbor session
/// `ah_session_id`.
pub struct LocalContextSource {
    ah_session_id: String,
}

impl LocalContextSource {
    /// A source for `ah_session_id`'s capture.
    pub fn for_session(ah_session_id: impl Into<String>) -> Arc<dyn ContextBreakdownSource> {
        Arc::new(Self {
            ah_session_id: ah_session_id.into(),
        })
    }
}

impl ContextBreakdownSource for LocalContextSource {
    fn fetch(
        &self,
        request: ContextAsk,
    ) -> BoxFuture<'static, Result<ContextBreakdown, ContextEndpointError>> {
        let ah_session_id = self.ah_session_id.clone();
        Box::pin(async move {
            let path = socket_path(&ah_session_id);
            // No channel: nothing of this launch's was captured here (a launch
            // with no capture, a transcript-only session).
            if !path.exists() {
                return Err(ContextEndpointError::NotCaptured);
            }
            let answer = ask(
                &path,
                &LocalAsk {
                    ah_session_id,
                    request_id: request.request_id,
                    refresh: request.refresh,
                },
                ASK_TIMEOUT,
            )
            .await
            .map_err(|error| match error {
                LocalAskError::Timeout | LocalAskError::Unreachable(_) => {
                    ContextEndpointError::HolderUnreachable
                }
                LocalAskError::Malformed(detail) => ContextEndpointError::Other(detail),
            })?;
            match (answer.result, answer.error) {
                (Some(result), None) => Ok(result),
                (None, Some(error)) => {
                    use ah_rest_api_contract::ContextBodyUnavailableReason as Reason;
                    let code = match error.code.as_str() {
                        "request_superseded" => Some(ContextBreakdownErrorCode::RequestSuperseded),
                        "body_unavailable" => Some(ContextBreakdownErrorCode::BodyUnavailable),
                        "unparseable_body" => Some(ContextBreakdownErrorCode::UnparseableBody),
                        _ => Some(ContextBreakdownErrorCode::HolderError),
                    };
                    let reason = match error.reason.as_deref() {
                        Some("session_ended") => Some(Reason::SessionEnded),
                        Some("evicted") => Some(Reason::Evicted),
                        Some("too_large") => Some(Reason::TooLarge),
                        Some("not_captured") => Some(Reason::NotCaptured),
                        _ => None,
                    };
                    Err(ContextEndpointError::from_refusal(
                        None,
                        code,
                        reason,
                        error.latest_request_id,
                        None,
                    ))
                }
                _ => Err(ContextEndpointError::Other(
                    "the capture process's answer is empty".into(),
                )),
            }
        })
    }
}
