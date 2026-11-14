// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The local capture's side of the context-breakdown channel
//! (`specs/LLM-Request-Capture.md` LRC-AREQ4; the protocol, the path and the
//! client are in [`ah_context_channel`]).
//!
//! The plaintext of a local capture is in the capture wrapper process, so this
//! process binds the owner-only channel at the path derived from the Agent
//! Harbor session id and answers each ask from its [`ContextHolder`].

use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;

use ah_context_channel::{AskHandler, LOCAL_SESSION_KEY, LocalAsk};
use ah_rest_api_contract::LlmProxyContextAnswer;

use super::holder::{ContextAsk, ContextHolder};
use super::hub::answer_of;

/// Answers the channel's asks from a holder.
struct HolderHandler(Arc<ContextHolder>);

impl AskHandler for HolderHandler {
    fn answer(
        &self,
        ask: LocalAsk,
    ) -> Pin<Box<dyn Future<Output = LlmProxyContextAnswer> + Send + '_>> {
        Box::pin(async move {
            answer_of(
                self.0
                    .answer(&ContextAsk {
                        session: LOCAL_SESSION_KEY.to_string(),
                        ah_session_id: ask.ah_session_id,
                        request_id: ask.request_id,
                        refresh: ask.refresh,
                    })
                    .await,
            )
        })
    }
}

/// Serve the channel at `path` with `holder` until the returned task is
/// aborted ([`ah_context_channel::serve`]).
pub fn serve(
    holder: Arc<ContextHolder>,
    path: &Path,
) -> std::io::Result<tokio::task::JoinHandle<()>> {
    ah_context_channel::serve(Arc::new(HolderHandler(holder)), path)
}
