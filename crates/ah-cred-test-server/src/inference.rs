// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Inference fixture endpoints that answer with provider limit headers
//! (`specs/Account-Limits-Dashboard.md` § Tests and fixtures; milestone AL2 of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`).
//!
//! `POST /v1/messages` answers in the Anthropic Messages shape and
//! `POST /v1/chat/completions` in the OpenAI Chat Completions shape. Each
//! request is answered with the [`InferenceReply`] scripted for the
//! credential it presents (`Authorization: Bearer <credential>` or
//! `x-api-key: <credential>`), else the default reply: a status and the
//! response headers, typically the Anthropic unified family
//! ([`unified_headers`]) or the Codex family ([`codex_headers`]). The body
//! is a fixed, invented reply (a rate-limit error body on 429).
//!
//! The script is set with `POST /api/inference/script` (or
//! [`crate::AppState::set_inference_script`] in process), and
//! `GET /api/inference/calls` reports how many requests each scripted account
//! made ([`InferenceReply::account`]), so tests can assert which account a
//! proxy actually used. Presented credentials are only compared, never
//! stored, logged or echoed.

use std::collections::BTreeMap;

use axum::{
    Json,
    extract::State,
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};

use crate::AppState;

/// One scripted answer: a status and the response headers to send with it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InferenceReply {
    /// The HTTP status.
    pub status: u16,
    /// Response headers, in order.
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    /// The invented account this reply answers for: the key its calls are
    /// counted under (`unscripted` when unset).
    #[serde(default)]
    pub account: Option<String>,
    /// The response body, replacing the endpoint's own (a message for a
    /// `200`, the fixture's rate-limit error for a `429`): a provider error
    /// a test scripts verbatim, such as Anthropic's organization refusal.
    #[serde(default)]
    pub body: Option<serde_json::Value>,
}

impl InferenceReply {
    /// A 200 answer with `headers`.
    pub fn ok(headers: Vec<(String, String)>) -> Self {
        Self {
            status: 200,
            headers,
            account: None,
            body: None,
        }
    }

    /// A 429 answer with `headers`.
    pub fn rate_limited(headers: Vec<(String, String)>) -> Self {
        Self {
            status: 429,
            headers,
            account: None,
            body: None,
        }
    }

    /// An error answer: `status` with `body`, and no headers.
    pub fn error(status: u16, body: serde_json::Value) -> Self {
        Self {
            status,
            headers: Vec::new(),
            account: None,
            body: Some(body),
        }
    }

    /// This reply, counted under `account`.
    pub fn for_account(mut self, account: &str) -> Self {
        self.account = Some(account.to_string());
        self
    }
}

/// What the inference endpoints answer.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InferenceScript {
    /// The answer per presented credential.
    #[serde(default)]
    pub by_credential: BTreeMap<String, InferenceReply>,
    /// The answer to any other credential (a bare 200 when unset).
    #[serde(default)]
    pub default_reply: Option<InferenceReply>,
}

/// The inference fixture's state: its script and the call counts per
/// answering reply's account.
#[derive(Debug, Default)]
pub(crate) struct InferenceState {
    pub(crate) script: InferenceScript,
    pub(crate) calls: BTreeMap<String, u64>,
    /// The shape of every `POST /v1/messages` request, in arrival order
    /// (milestone AL25: the probe must stay minimal).
    pub(crate) messages_requests: Vec<MessagesRequestShape>,
}

/// The shape of one `POST /v1/messages` request, as the setup-token probe
/// tests check it (Account Limits Dashboard AL25): the answering reply's
/// account, `max_tokens`, the model and how many messages it carried, and
/// the request headers that are not credentials. Never a message's content
/// and never the presented credential.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessagesRequestShape {
    /// The account its call was counted under (`unscripted` when unset).
    pub account: String,
    /// The body's `max_tokens`, when it is a number.
    pub max_tokens: Option<u64>,
    /// The body's `model`.
    pub model: Option<String>,
    /// How many entries `messages` held.
    pub messages: Option<usize>,
    /// The `anthropic-beta` header.
    pub anthropic_beta: Option<String>,
    /// The `anthropic-version` header.
    pub anthropic_version: Option<String>,
    /// The `user-agent` header.
    pub user_agent: Option<String>,
    /// The `x-app` header.
    pub x_app: Option<String>,
    /// Whether the body's `system` prompt opens with Claude Code's identity
    /// (a fixed, non-secret string; the prompt itself is not kept).
    pub claude_code_system: bool,
}

/// One Anthropic unified window of [`unified_headers`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UnifiedWindow {
    /// The header label: `5h`, `7d`, `7d_oi` or `overage`.
    pub label: &'static str,
    /// The used fraction, 0-1 (above 1 while exceeded).
    pub utilization: f64,
    /// The reset, Unix seconds.
    pub reset_unix_secs: i64,
    /// `allowed`, `allowed_warning` or `rejected`.
    pub status: &'static str,
}

/// The `anthropic-ratelimit-unified-<w>-{utilization,reset,status}` headers
/// of `windows`, in the shape Claude Code 2.1.300 reads (`-utilization` a
/// 0-1 fraction, `-reset` Unix seconds).
pub fn unified_headers(windows: &[UnifiedWindow]) -> Vec<(String, String)> {
    windows
        .iter()
        .flat_map(|window| {
            let prefix = format!("anthropic-ratelimit-unified-{}", window.label);
            [
                (
                    format!("{prefix}-utilization"),
                    window.utilization.to_string(),
                ),
                (
                    format!("{prefix}-reset"),
                    window.reset_unix_secs.to_string(),
                ),
                (format!("{prefix}-status"), window.status.to_string()),
            ]
        })
        .collect()
}

/// One Codex window of [`codex_headers`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CodexWindow {
    /// `primary` or `secondary`.
    pub slot: &'static str,
    /// The used share, 0-100.
    pub used_percent: f64,
    /// The window length in minutes (300, 10080, …).
    pub window_minutes: i64,
    /// The reset, Unix seconds.
    pub reset_unix_secs: i64,
}

/// The `x-codex-<slot>-{used-percent,window-minutes,reset-at}` headers of
/// `windows` (`parse_rate_limit_for_limit` in
/// `third-party/codex/codex-rs/codex-api/src/rate_limits.rs`).
pub fn codex_headers(windows: &[CodexWindow]) -> Vec<(String, String)> {
    windows
        .iter()
        .flat_map(|window| {
            let prefix = format!("x-codex-{}", window.slot);
            [
                (
                    format!("{prefix}-used-percent"),
                    window.used_percent.to_string(),
                ),
                (
                    format!("{prefix}-window-minutes"),
                    window.window_minutes.to_string(),
                ),
                (
                    format!("{prefix}-reset-at"),
                    window.reset_unix_secs.to_string(),
                ),
            ]
        })
        .collect()
}

/// The credential a request presents: the bearer token, else `x-api-key`.
fn presented_credential(headers: &HeaderMap) -> Option<String> {
    let bearer = headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .map(str::trim);
    let api_key = headers.get("x-api-key").and_then(|value| value.to_str().ok()).map(str::trim);
    bearer.or(api_key).filter(|value| !value.is_empty()).map(str::to_string)
}

/// The scripted reply for this request, counting the call.
fn reply_for(state: &AppState, headers: &HeaderMap) -> InferenceReply {
    let credential = presented_credential(headers).unwrap_or_default();
    state.with_inference(|inference| {
        let reply = inference
            .script
            .by_credential
            .get(&credential)
            .or(inference.script.default_reply.as_ref())
            .cloned()
            .unwrap_or_else(|| InferenceReply::ok(Vec::new()));
        let account = reply.account.clone().unwrap_or_else(|| "unscripted".to_string());
        *inference.calls.entry(account).or_default() += 1;
        reply
    })
}

/// Build the response: the scripted status and headers, and `body`.
fn respond(reply: &InferenceReply, body: serde_json::Value) -> Response {
    let status = StatusCode::from_u16(reply.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let mut response = (status, Json(body)).into_response();
    for (name, value) in &reply.headers {
        if let (Ok(name), Ok(value)) = (
            HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_str(value),
        ) {
            response.headers_mut().append(name, value);
        }
    }
    response
}

pub(crate) async fn anthropic_messages(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let mut reply = reply_for(&state, &headers);
    // The request's shape only (AL25): never a message's content, never the
    // presented credential.
    let parsed: Option<serde_json::Value> = serde_json::from_slice(&body).ok();
    let header =
        |name: &str| headers.get(name).and_then(|value| value.to_str().ok()).map(str::to_string);
    let shape = MessagesRequestShape {
        account: reply.account.clone().unwrap_or_else(|| "unscripted".to_string()),
        max_tokens: parsed.as_ref().and_then(|body| body.get("max_tokens")?.as_u64()),
        model: parsed.as_ref().and_then(|body| body.get("model")?.as_str().map(str::to_string)),
        messages: parsed.as_ref().and_then(|body| body.get("messages")?.as_array().map(Vec::len)),
        anthropic_beta: header("anthropic-beta"),
        anthropic_version: header("anthropic-version"),
        user_agent: header("user-agent"),
        x_app: header("x-app"),
        claude_code_system: parsed
            .as_ref()
            .and_then(|body| body.get("system")?.as_str().map(str::to_string))
            .is_some_and(|system| {
                system.starts_with("You are Claude Code, Anthropic's official CLI")
            }),
    };
    state.with_inference(|inference| inference.messages_requests.push(shape));
    // A token issued by the consent page (`crate::consent`) is answered with the
    // organization of the account it was issued to, as the real API names the
    // organization of the subscription behind an OAuth token. An explicit
    // script for the credential wins.
    if let Some(credential) = presented_credential(&headers) {
        let explicit = state.with_inference(|i| i.script.by_credential.contains_key(&credential));
        if !explicit {
            if let Some((_account, Some(org))) = state.with_consent(|c| c.probe(&credential)) {
                reply.headers.push(("anthropic-organization-id".to_string(), org));
            }
        }
    }
    let body = if let Some(body) = reply.body.clone() {
        body
    } else if reply.status == 429 {
        serde_json::json!({
            "type": "error",
            "error": {"type": "rate_limit_error", "message": "Fixture rate limit reached."}
        })
    } else {
        serde_json::json!({
            "id": "msg_fixture_0001",
            "type": "message",
            "role": "assistant",
            "model": "fixture-model",
            "content": [{"type": "text", "text": "fixture reply"}],
            "stop_reason": "end_turn",
            "stop_sequence": null,
            "usage": {"input_tokens": 3, "output_tokens": 2}
        })
    };
    respond(&reply, body)
}

pub(crate) async fn openai_chat_completions(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    let reply = reply_for(&state, &headers);
    let body = if reply.status == 429 {
        serde_json::json!({
            "error": {"type": "usage_limit_reached", "message": "Fixture usage limit reached."}
        })
    } else {
        serde_json::json!({
            "id": "chatcmpl-fixture-0001",
            "object": "chat.completion",
            "created": 1_760_000_000,
            "model": "fixture-model",
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "fixture reply"},
                "finish_reason": "stop"
            }],
            "usage": {"prompt_tokens": 3, "completion_tokens": 2, "total_tokens": 5}
        })
    };
    respond(&reply, body)
}

pub(crate) async fn set_script(
    State(state): State<AppState>,
    Json(script): Json<InferenceScript>,
) -> StatusCode {
    state.set_inference_script(script);
    StatusCode::NO_CONTENT
}

pub(crate) async fn calls(State(state): State<AppState>) -> Json<BTreeMap<String, u64>> {
    Json(state.inference_calls())
}

/// `POST /v1/responses` and `POST /backend-api/codex/responses`: the OpenAI
/// Responses API and Codex's ChatGPT backend route to it (milestone AL19,
/// which counts that no collection reaches an inference endpoint). Counted
/// like every inference call and answered with a minimal completed response.
pub(crate) async fn openai_responses(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    let reply = reply_for(&state, &headers);
    let body = serde_json::json!({
        "id": "resp_fixture_0001",
        "object": "response",
        "status": "completed",
        "model": "fixture-model",
        "output": [],
        "usage": {"input_tokens": 3, "output_tokens": 2, "total_tokens": 5}
    });
    respond(&reply, body)
}

/// A Code Assist inference RPC (`/v1internal:generateContent`,
/// `:streamGenerateContent`, `:countTokens`; milestone AL19): counted like
/// every inference call and answered with a minimal candidate.
pub(crate) fn code_assist_inference(state: &AppState, headers: &HeaderMap) -> Response {
    let reply = reply_for(state, headers);
    let body = serde_json::json!({
        "response": {
            "candidates": [{"content": {"role": "model", "parts": [{"text": "fixture reply"}]}}],
            "usageMetadata": {"promptTokenCount": 3, "candidatesTokenCount": 2}
        }
    });
    respond(&reply, body)
}
