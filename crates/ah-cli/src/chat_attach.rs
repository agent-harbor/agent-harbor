// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Attaching to an existing web-chat conversation through the Electron
//! automation host (`specs/Cloud-Session-Event-Capture.md` CACP-AREQ2,
//! § Electron/CDP Attach & Live Observation Protocol): `attachSession`
//! answers the conversation's history, `observeSessionEvents` notifications
//! follow it live, and `detachSession` stops observing without touching the
//! remote conversation.
//!
//! Shared by `ah ask --attach <url-or-id>` and `ah acp agent chat`'s
//! `session/load`. The client is synchronous (the host speaks JSON-RPC over
//! stdio, [`ElectronRpcClient`]); callers run it on a blocking thread.
//!
//! Every history item and live event carries an `id` from the host (a
//! provider message id, or one the host derives from turn, position and
//! content). [`ChatAttachment`] drops every id it has already delivered, so
//! an event the host re-sends live after it was part of the history is
//! delivered once.

use std::collections::{HashSet, VecDeque};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow};
use serde_json::{Value, json};

use ah_core::nodejs_interpreter::find_electron_for_automation;

use crate::cloud_coding::{
    ChatService, ElectronRpcClient, RPC_AUTHENTICATION_FAILED, automation_rpc_error,
};

/// How long the host may take to open, verify and extract a conversation.
pub(crate) const ATTACH_TIMEOUT: Duration = Duration::from_secs(180);

/// How long a detach may take.
pub(crate) const DETACH_TIMEOUT: Duration = Duration::from_secs(30);

/// The `data.code` of the host's `-32003` answer to an attach whose profile
/// is signed out.
pub(crate) const LOGIN_REQUIRED: &str = "login_required";

/// Why an attach failed.
#[derive(Debug)]
pub(crate) enum AttachFailure {
    /// The profile is not signed in to the provider. `details` is the host's
    /// error data, including the CDP handoff a person signs in through.
    LoginRequired { message: String, details: Value },
    /// Anything else.
    Other(anyhow::Error),
}

impl std::fmt::Display for AttachFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::LoginRequired { message, .. } => write!(f, "login required: {message}"),
            Self::Other(error) => write!(f, "{error:#}"),
        }
    }
}

/// What to attach to.
#[derive(Clone, Debug)]
pub(crate) struct AttachRequest {
    pub(crate) service: ChatService,
    /// The conversation's URL or id.
    pub(crate) target: String,
    /// The Agent Browser Profile signed in to the service.
    pub(crate) profile: std::path::PathBuf,
    /// Only history after this event id is answered, when given.
    pub(crate) cursor: Option<String>,
}

/// One attached conversation.
pub(crate) struct ChatAttachment {
    client: ElectronRpcClient,
    automation_session_id: String,
    resolved_url: String,
    conversation_id: Option<String>,
    history: Vec<Value>,
    /// Live events that arrived with the attach answer.
    pending: VecDeque<Value>,
    seen: HashSet<String>,
}

/// The identity of a history item or live event: the host's `id`, else one
/// derived from its turn, kind and content.
pub(crate) fn event_identity(item: &Value) -> String {
    if let Some(id) = item.get("id").and_then(Value::as_str).filter(|id| !id.is_empty()) {
        return id.to_owned();
    }
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(item.to_string().as_bytes());
    format!(
        "derived:{}:{}:{}",
        item.get("turnIndex").and_then(Value::as_u64).unwrap_or(0),
        item.get("event")
            .or_else(|| item.get("role"))
            .and_then(Value::as_str)
            .unwrap_or(""),
        hex::encode(&digest[..8])
    )
}

impl ChatAttachment {
    /// Spawn the host, attach to `request.target`, and collect the history.
    pub(crate) fn attach(
        request: &AttachRequest,
        display: &crate::display_session::DisplaySession,
        on_spawn: &mut dyn FnMut(u32),
    ) -> Result<Self, AttachFailure> {
        let config = find_electron_for_automation().map_err(|e| {
            AttachFailure::Other(anyhow!("the browser automation host cannot start: {e}"))
        })?;
        let mut client = ElectronRpcClient::spawn(&config, &request.profile, display)
            .map_err(AttachFailure::Other)?;
        on_spawn(client.process_id());
        let ready = Duration::from_secs(
            std::env::var("AH_ELECTRON_READY_TIMEOUT_SECS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(120),
        );
        client.wait_for_ready(ready).map_err(AttachFailure::Other)?;
        Self::attach_with(client, request)
    }

    /// [`Self::attach`] on a host that is ready.
    fn attach_with(
        mut client: ElectronRpcClient,
        request: &AttachRequest,
    ) -> Result<Self, AttachFailure> {
        let mut params = json!({
            "service": request.service.to_provider_string(),
            "targetUrlOrId": request.target,
            "profilePath": request.profile.to_string_lossy(),
            "timeout": ATTACH_TIMEOUT.as_secs(),
        });
        if let Some(cursor) = &request.cursor {
            params["cursor"] = json!(cursor);
        }
        let (result, early) = match client.call_attach_session(params, ATTACH_TIMEOUT) {
            Ok(answer) => answer,
            Err(error) => {
                let _ = client.shutdown();
                return Err(login_failure(&error).unwrap_or(AttachFailure::Other(error)));
            }
        };
        let automation_session_id = result
            .get("automationSessionId")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                AttachFailure::Other(anyhow!("attachSession answered no automationSessionId"))
            })?
            .to_owned();
        let mut attachment = Self {
            client,
            automation_session_id,
            resolved_url: result
                .get("resolvedUrl")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            conversation_id: result
                .get("conversationId")
                .and_then(Value::as_str)
                .map(str::to_owned),
            history: Vec::new(),
            pending: VecDeque::new(),
            seen: HashSet::new(),
        };
        for item in result
            .get("initialHistory")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
        {
            if attachment.seen.insert(event_identity(&item)) {
                attachment.history.push(item);
            }
        }
        for params in early {
            if let Some(event) = attachment.event_of(&params) {
                attachment.pending.push_back(event);
            }
        }
        Ok(attachment)
    }

    /// The conversation's history, oldest first, as the host answered it.
    pub(crate) fn history(&self) -> &[Value] {
        &self.history
    }

    /// The page the host attached to.
    pub(crate) fn resolved_url(&self) -> &str {
        &self.resolved_url
    }

    /// The provider's conversation id, when the host resolved it.
    pub(crate) fn conversation_id(&self) -> Option<&str> {
        self.conversation_id.as_deref()
    }

    /// The host's id of the attachment.
    pub(crate) fn automation_session_id(&self) -> &str {
        &self.automation_session_id
    }

    /// The event of an `observeSessionEvents` notification's params, when it
    /// is this attachment's and not delivered yet.
    fn event_of(&mut self, params: &Value) -> Option<Value> {
        if params.get("automationSessionId").and_then(Value::as_str)
            != Some(self.automation_session_id.as_str())
        {
            return None;
        }
        let event = params.get("event")?.clone();
        self.seen.insert(event_identity(&event)).then_some(event)
    }

    /// The next live event not delivered before, waiting at most `tick`.
    pub(crate) fn next_event(&mut self, tick: Duration) -> Result<Option<Value>> {
        if let Some(event) = self.pending.pop_front() {
            return Ok(Some(event));
        }
        let deadline = std::time::Instant::now() + tick;
        loop {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            let Some(params) = self.client.next_observed_session_event(left)? else {
                return Ok(None);
            };
            if let Some(event) = self.event_of(&params) {
                return Ok(Some(event));
            }
            if left.is_zero() {
                return Ok(None);
            }
        }
    }

    /// Stop observing (closing the host's hidden page) and shut the host
    /// down. The remote conversation is not touched. Answers the host's
    /// `detachSession` result.
    pub(crate) fn detach(mut self) -> Result<Value> {
        let result = self
            .client
            .call_detach_session(&self.automation_session_id, true, DETACH_TIMEOUT)
            .context("detaching from the conversation");
        let _ = self.client.shutdown();
        result
    }
}

/// The login failure an attach error is, if it is one: the host's `-32003`
/// answer. Its `data` carries `code: "login_required"` and the CDP handoff
/// metadata; an older host's answer without them is a login failure still.
fn login_failure(error: &anyhow::Error) -> Option<AttachFailure> {
    let rpc = automation_rpc_error(error)?;
    (rpc.code == RPC_AUTHENTICATION_FAILED).then(|| AttachFailure::LoginRequired {
        message: rpc.message.clone(),
        details: rpc.data.clone().unwrap_or(Value::Null),
    })
}

/// The conversation id a target names: the last path segment of a URL
/// (`https://chatgpt.com/c/<id>`), or the target itself.
pub(crate) fn conversation_id_of(target: &str) -> Option<String> {
    let target = target.trim();
    if target.is_empty() {
        return None;
    }
    if target.contains("://") {
        return url::Url::parse(target).ok().and_then(|url| {
            url.path_segments()
                .and_then(|mut segments| segments.rfind(|s| !s.is_empty()))
                .map(str::to_owned)
        });
    }
    Some(target.to_owned())
}

/// One history item or live event as display text: `(role, text)`, role
/// `user` or `assistant`. `None` for events with no text of their own.
pub(crate) fn display_text(item: &Value) -> Option<(&'static str, String)> {
    let text = |key: &str| item.get(key).and_then(Value::as_str).unwrap_or_default().to_owned();
    if let Some(role) = item.get("role").and_then(Value::as_str) {
        let role = if role == "user" { "user" } else { "assistant" };
        return Some((role, text("content")));
    }
    match item.get("event").and_then(Value::as_str)? {
        "user_message" => Some(("user", text("content"))),
        "text_delta" | "code_delta" | "thinking_delta" => Some(("assistant", text("content"))),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identities_prefer_the_host_id_and_derive_otherwise() {
        assert_eq!(event_identity(&json!({"id": "m-1", "content": "x"})), "m-1");
        let a = event_identity(&json!({"turnIndex": 2, "event": "text_delta", "content": "x"}));
        let b = event_identity(&json!({"turnIndex": 2, "event": "text_delta", "content": "y"}));
        assert!(a.starts_with("derived:2:text_delta:"), "{a}");
        assert_ne!(a, b);
        assert_eq!(
            a,
            event_identity(&json!({"turnIndex": 2, "event": "text_delta", "content": "x"}))
        );
    }

    #[test]
    fn conversation_ids_come_from_urls_or_ids() {
        assert_eq!(
            conversation_id_of("https://chatgpt.com/c/68f0-1/").as_deref(),
            Some("68f0-1")
        );
        assert_eq!(conversation_id_of(" 68f0-1 ").as_deref(), Some("68f0-1"));
        assert_eq!(conversation_id_of(""), None);
    }

    #[test]
    fn display_text_names_roles() {
        assert_eq!(
            display_text(&json!({"role": "user", "content": "q"})),
            Some(("user", "q".to_owned()))
        );
        assert_eq!(
            display_text(&json!({"event": "text_delta", "content": "a"})),
            Some(("assistant", "a".to_owned()))
        );
        assert_eq!(display_text(&json!({"event": "completed"})), None);
    }
}
