// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The provider probe a recorder asks for before it resumes a session the
//! provider's overload stopped (HD-AREQ6, `specs/Halt-Discovery.md` →
//! "Probe before prompting").
//!
//! At each scheduled wake of an overload-resume episode, the recorder sends
//! the proxy an `OverloadProbe` naming the held sequence
//! ([`crate::notification_socket::ExpectedEventResponse::OverloadProbe`]).
//! The proxy sends the provider one minimal request with the session's own
//! credentials and model, the [`ProbeTemplate`] it kept at the sequence's
//! latest hand-off ([`crate::overload_sequence::OverloadHoldSequences::refresh_probe_template`]),
//! and answers on that connection alone with what it found
//! ([`crate::notification_socket::ExpectedEventRequest::OverloadProbeResult`]):
//! the provider is answering again, still overloaded, failing for another
//! reason, or there is no such sequence. Only the first answer lets the
//! recorder type its resume prompt, because a prompt re-sends the whole
//! conversation, and one the provider refuses at once is wasted.
//!
//! The probe is not the session's traffic. It is sent straight to the
//! provider with the proxy's HTTP client: it does not pass through the
//! overload absorption, the credential switching or the limit recording, it
//! is not captured or reported as an LLM request, it is not counted for
//! usage or cost, the silence detector does not see it, and it neither
//! extends nor ends the held sequence.

use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt as _;
use reqwest::header::{
    ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_TYPE, HeaderMap, HeaderValue,
};

use crate::notification_socket::{
    OverloadProbeData, OverloadProbeResultData, overload_probe_outcomes,
};
use crate::overload::{ResponsesEventKind, classify_responses_event, is_overload_error_response};
use crate::overload_sequence::{NoSequence, OverloadHoldSequences};

/// The text of the probe's one user input.
pub const PROBE_INPUT_TEXT: &str = "ping";

/// The longest [`OverloadProbeResultData::detail`], in characters.
pub const MAX_DETAIL_CHARS: usize = 300;

/// How long the proxy waits for the provider to decide a probe before it
/// reports it `failed`. The recorder waits at most as long
/// (`specs/Halt-Discovery.md` → "Probe before prompting": the smaller of
/// `first_interval` and 60 s) and concludes `unanswered` without an answer,
/// so a probe never outlives the recorder's interest in it by more than this.
pub const DEFAULT_PROBE_TIMEOUT: Duration = Duration::from_secs(60);

/// The largest error answer read to classify it: an overload body is a short
/// JSON document.
const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;

/// The most of a `2xx` event stream read without a deciding event before the
/// probe takes the provider for answering: a provider that streams this much
/// is answering, as the stream hold-back releases a stream at its own byte
/// budget ([`crate::overload::StreamHoldBack`]).
const MAX_UNDECIDED_STREAM_BYTES: usize = crate::overload::DEFAULT_HOLD_BACK_BYTES;

/// The members of the session's request a probe keeps: what the provider
/// needs to accept a request of the session's model in its mode (the ChatGPT
/// backend refuses a request without `instructions`, and requires `stream`
/// and `store: false`). Everything else, the conversation, its tools and its
/// cache key among it, is dropped, and the input is one user message.
const KEPT_MEMBERS: [&str; 5] = ["model", "instructions", "store", "stream", "reasoning"];

/// The probe's request body for a session whose latest handed-back request
/// was `request` (a Responses request, or a Responses-over-WebSocket
/// `response.create`): its [`KEPT_MEMBERS`], `stream: true` when it named no
/// `stream` (a WebSocket turn, which the probe sends over HTTPS), and
/// [`PROBE_INPUT_TEXT`] as the only input. It carries no
/// `max_output_tokens`: the probe stops reading at the provider's first
/// output or terminal event and drops the connection instead
/// ([`ProbeStream`]). `None` when `request` is not a JSON object naming a
/// model.
pub fn probe_request_body(request: &serde_json::Value) -> Option<serde_json::Value> {
    let object = request.as_object()?;
    object.get("model")?.as_str()?;
    let mut body = serde_json::Map::new();
    for member in KEPT_MEMBERS {
        if let Some(value) = object.get(member) {
            body.insert(member.to_string(), value.clone());
        }
    }
    body.entry("stream").or_insert(serde_json::Value::Bool(true));
    body.insert(
        "input".to_string(),
        serde_json::json!([{
            "type": "message",
            "role": "user",
            "content": [{"type": "input_text", "text": PROBE_INPUT_TEXT}],
        }]),
    );
    Some(serde_json::Value::Object(body))
}

/// The probe request of one session: where its latest handed-back request
/// went, with the headers (the credential among them) it went with, and the
/// reduced body ([`probe_request_body`]). Held in memory only; its `Debug`
/// names no header value.
#[derive(Clone)]
pub struct ProbeTemplate {
    client: reqwest::Client,
    url: reqwest::Url,
    headers: HeaderMap,
    body: Vec<u8>,
}

impl ProbeTemplate {
    /// The probe of a session whose latest handed-back request `request`
    /// was sent to `url` with `headers` by `client`. The headers lose what
    /// described the original body (its length and coding) and the agent's
    /// `Accept-Encoding`, so the provider answers in a coding the probe
    /// reads as it streams; the body is JSON. `None` when `request` cannot
    /// be reduced ([`probe_request_body`]).
    pub fn new(
        client: reqwest::Client,
        url: reqwest::Url,
        mut headers: HeaderMap,
        request: &serde_json::Value,
    ) -> Option<Self> {
        let body = serde_json::to_vec(&probe_request_body(request)?).ok()?;
        headers.remove(CONTENT_LENGTH);
        headers.remove(CONTENT_ENCODING);
        headers.remove(ACCEPT_ENCODING);
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        Some(Self {
            client,
            url,
            headers,
            body,
        })
    }

    /// Where the probe is sent.
    pub fn url(&self) -> &reqwest::Url {
        &self.url
    }

    /// The probe's request body.
    pub fn body(&self) -> &[u8] {
        &self.body
    }

    /// The probe's request headers.
    pub fn headers(&self) -> &HeaderMap {
        &self.headers
    }
}

impl std::fmt::Debug for ProbeTemplate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProbeTemplate")
            .field("url", &self.url.as_str())
            .field("headers", &self.headers.keys().collect::<Vec<_>>())
            .field("body_bytes", &self.body.len())
            .finish()
    }
}

impl PartialEq for ProbeTemplate {
    fn eq(&self, other: &Self) -> bool {
        self.url == other.url && self.headers == other.headers && self.body == other.body
    }
}

impl Eq for ProbeTemplate {}

/// What one probe found: one of [`overload_probe_outcomes`], the provider's
/// status (0 when it gave none) and, for an overload or a failure, a short
/// description.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeVerdict {
    /// One of [`overload_probe_outcomes`].
    pub outcome: u8,
    /// The provider's HTTP status; 0 when it answered with none.
    pub status: u16,
    /// A short description (at most [`MAX_DETAIL_CHARS`]); empty for a
    /// recovery.
    pub detail: String,
}

impl ProbeVerdict {
    /// The provider began answering.
    pub fn recovered(status: u16) -> Self {
        Self {
            outcome: overload_probe_outcomes::RECOVERED,
            status,
            detail: String::new(),
        }
    }

    /// The provider answered with the overload.
    pub fn overloaded(status: u16, detail: &str) -> Self {
        Self {
            outcome: overload_probe_outcomes::OVERLOADED,
            status,
            detail: truncate_detail(detail),
        }
    }

    /// The probe failed for another reason.
    pub fn failed(status: u16, detail: &str) -> Self {
        Self {
            outcome: overload_probe_outcomes::FAILED,
            status,
            detail: truncate_detail(detail),
        }
    }
}

/// `detail` cut to [`MAX_DETAIL_CHARS`] characters, on whitespace collapsed
/// to single spaces.
fn truncate_detail(detail: &str) -> String {
    detail
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(MAX_DETAIL_CHARS)
        .collect()
}

/// The verdict on a non-`2xx` answer with `body` (decoded): the overload
/// signal ([`is_overload_error_response`]) is [`overload_probe_outcomes::OVERLOADED`],
/// anything else [`overload_probe_outcomes::FAILED`] with the body as its
/// detail.
pub fn verdict_of_error_answer(status: u16, body: &[u8]) -> ProbeVerdict {
    if is_overload_error_response(status, body) {
        return ProbeVerdict::overloaded(status, crate::overload::SERVER_IS_OVERLOADED);
    }
    ProbeVerdict::failed(status, &String::from_utf8_lossy(body))
}

/// Reads a `2xx` Responses event stream until it decides the probe: the
/// first output event, or the end of the turn without an error, is a
/// recovery; an overload `response.failed` (or wrapped overload `error`) is
/// the overload; another `response.failed` or `error` is a failure. A
/// lifecycle event such as `response.created` decides nothing, because the
/// provider's overload arrives as a `response.failed` after it, before any
/// output (the case [`crate::overload::StreamHoldBack`] retries).
#[derive(Debug)]
pub struct ProbeStream {
    status: u16,
    held: Vec<u8>,
    scanned: usize,
}

impl ProbeStream {
    /// A stream answered with `status`, nothing read yet.
    pub fn new(status: u16) -> Self {
        Self {
            status,
            held: Vec::new(),
            scanned: 0,
        }
    }

    /// Read `chunk`; the verdict once an event decides it.
    pub fn push(&mut self, chunk: &[u8]) -> Option<ProbeVerdict> {
        self.held.extend_from_slice(chunk);
        while let Some(len) = crate::overload::complete_event_len(&self.held[self.scanned..]) {
            let event =
                String::from_utf8_lossy(&self.held[self.scanned..self.scanned + len]).into_owned();
            self.scanned += len;
            if let Some(verdict) = verdict_of_event(&event, self.status) {
                return Some(verdict);
            }
        }
        if self.held.len() >= MAX_UNDECIDED_STREAM_BYTES {
            return Some(ProbeVerdict::recovered(self.status));
        }
        None
    }

    /// The verdict on a stream that ended: its last event, when it decides,
    /// else a failure, since the provider ended the stream without answering.
    pub fn finish(&mut self) -> ProbeVerdict {
        if self.scanned < self.held.len() {
            let rest = String::from_utf8_lossy(&self.held[self.scanned..]).into_owned();
            self.scanned = self.held.len();
            if let Some(verdict) = verdict_of_event(&rest, self.status) {
                return verdict;
            }
        }
        ProbeVerdict::failed(self.status, "the stream ended before any answer")
    }
}

/// The verdict one SSE event gives, if it decides the probe.
fn verdict_of_event(event: &str, status: u16) -> Option<ProbeVerdict> {
    match classify_responses_event(event) {
        ResponsesEventKind::Output => Some(ProbeVerdict::recovered(status)),
        ResponsesEventKind::OverloadFailed => Some(ProbeVerdict::overloaded(
            status,
            crate::overload::SERVER_IS_OVERLOADED,
        )),
        ResponsesEventKind::Terminal => {
            let data = event_json(event);
            let kind = data
                .as_ref()
                .and_then(|value| value.get("type"))
                .and_then(serde_json::Value::as_str);
            match kind {
                // The turn ended without an error: the provider answered.
                // `[DONE]` has no JSON and no type.
                Some("response.completed" | "response.done" | "response.incomplete") | None => {
                    Some(ProbeVerdict::recovered(status))
                }
                _ => {
                    let detail = data
                        .as_ref()
                        .map(|value| {
                            value
                                .pointer("/response/error")
                                .or_else(|| value.get("error"))
                                .unwrap_or(value)
                                .to_string()
                        })
                        .unwrap_or_default();
                    Some(ProbeVerdict::failed(status, &detail))
                }
            }
        }
        ResponsesEventKind::Other => None,
    }
}

/// The JSON of an SSE event's `data:` lines, joined; `None` without JSON.
fn event_json(event: &str) -> Option<serde_json::Value> {
    let data: Vec<&str> = event
        .lines()
        .filter_map(|line| line.trim_end_matches('\r').strip_prefix("data:"))
        .map(|rest| rest.strip_prefix(' ').unwrap_or(rest))
        .collect();
    serde_json::from_str(&data.join("\n")).ok()
}

/// Send `template`'s probe and decide it within `timeout`. Never retried:
/// one request per probe.
pub async fn send_probe(template: &ProbeTemplate, timeout: Duration) -> ProbeVerdict {
    match tokio::time::timeout(timeout, send_probe_once(template)).await {
        Ok(verdict) => verdict,
        Err(_) => ProbeVerdict::failed(
            0,
            &format!(
                "the provider did not decide the probe within {} ms",
                timeout.as_millis()
            ),
        ),
    }
}

/// [`send_probe`] without its bound. The answer is read only until it
/// decides; dropping the response then drops the connection, so the
/// provider stops generating.
async fn send_probe_once(template: &ProbeTemplate) -> ProbeVerdict {
    let response = match template
        .client
        .post(template.url.clone())
        .headers(template.headers.clone())
        .body(template.body.clone())
        .send()
        .await
    {
        Ok(response) => response,
        // Without the URL: the error says what failed, and the URL is in
        // the proxy's log already.
        Err(error) => {
            return ProbeVerdict::failed(0, &format!("transport: {}", error.without_url()));
        }
    };
    let status = response.status().as_u16();
    if !response.status().is_success() {
        let coding = response
            .headers()
            .get(CONTENT_ENCODING)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let body = read_bounded_body(response, MAX_ERROR_BODY_BYTES).await;
        let decoded = crate::content_coding::decode_content_coding(
            coding.as_deref(),
            &body,
            MAX_ERROR_BODY_BYTES,
        )
        .map(std::borrow::Cow::into_owned)
        .unwrap_or(body);
        return verdict_of_error_answer(status, &decoded);
    }
    let streamed = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.contains("text/event-stream"));
    if !streamed {
        // A whole JSON document came back: the provider answered.
        return ProbeVerdict::recovered(status);
    }
    let mut stream = ProbeStream::new(status);
    let mut body = response.bytes_stream();
    while let Some(chunk) = body.next().await {
        match chunk {
            Ok(chunk) => {
                if let Some(verdict) = stream.push(&chunk) {
                    return verdict;
                }
            }
            Err(error) => {
                return ProbeVerdict::failed(status, &format!("stream: {}", error.without_url()));
            }
        }
    }
    stream.finish()
}

/// Up to `max` bytes of `response`'s body; what was read when reading fails.
async fn read_bounded_body(response: reqwest::Response, max: usize) -> Vec<u8> {
    let mut body = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(Ok(chunk)) = stream.next().await {
        let room = max.saturating_sub(body.len());
        body.extend_from_slice(&chunk[..chunk.len().min(room)]);
        if body.len() >= max {
            break;
        }
    }
    body
}

/// Answers the recorders' probes of the held sequences of one proxy
/// ([`crate::notification_socket::NotificationSocketServer::set_overload_prober`]).
/// Cloning shares the sequences.
#[derive(Debug, Clone)]
pub struct OverloadProber {
    sequences: OverloadHoldSequences,
    timeout: Duration,
}

impl OverloadProber {
    /// A prober of `sequences`, the proxy's own, bounded by
    /// [`DEFAULT_PROBE_TIMEOUT`].
    pub fn new(sequences: OverloadHoldSequences) -> Self {
        Self {
            sequences,
            timeout: DEFAULT_PROBE_TIMEOUT,
        }
    }

    /// The same prober, bounded by `timeout` instead.
    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// A recorder began a new agent turn while the sequence `started` names
    /// is open: restart that sequence's turn hold
    /// ([`OverloadHoldSequences::turn_started`]).
    pub fn turn_started(&self, started: &crate::notification_socket::OverloadTurnStartedData) {
        let sequence_id = String::from_utf8_lossy(&started.sequence_id);
        if self.sequences.turn_started(&sequence_id) {
            tracing::info!(%sequence_id, "a new turn of a held overload sequence: its hold restarts");
        } else {
            tracing::debug!(%sequence_id, "a new turn for no open overload sequence; nothing to restart");
        }
    }

    /// Probe the provider of the sequence `probe` names, and say what it
    /// found: [`overload_probe_outcomes::NO_SEQUENCE`] when no such sequence
    /// is open, [`overload_probe_outcomes::FAILED`] when it is open but has
    /// no template to probe with.
    pub async fn probe(&self, probe: &OverloadProbeData) -> OverloadProbeResultData {
        let sequence_id = String::from_utf8_lossy(&probe.sequence_id).into_owned();
        let template: Arc<ProbeTemplate> = match self.sequences.probe_template(&sequence_id) {
            Err(NoSequence) => {
                tracing::info!(
                    sequence_id,
                    probe_id = probe.probe_id,
                    "Overload probe: no such held sequence"
                );
                return no_sequence(probe);
            }
            Ok(None) => {
                return result_of(
                    probe,
                    ProbeVerdict::failed(0, "no probe request is kept for this sequence"),
                );
            }
            Ok(Some(template)) => template,
        };
        let verdict = send_probe(&template, self.timeout).await;
        tracing::info!(
            sequence_id,
            probe_id = probe.probe_id,
            outcome = verdict.outcome,
            status = verdict.status,
            detail = %verdict.detail,
            "Overload probe answered"
        );
        result_of(probe, verdict)
    }
}

/// The answer to `probe` when its sequence is not open, or the proxy holds
/// no sequences at all.
pub fn no_sequence(probe: &OverloadProbeData) -> OverloadProbeResultData {
    OverloadProbeResultData {
        sequence_id: probe.sequence_id.clone(),
        probe_id: probe.probe_id,
        outcome: overload_probe_outcomes::NO_SEQUENCE,
        status: 0,
        detail: Vec::new(),
    }
}

/// The answer to `probe` carrying `verdict`.
fn result_of(probe: &OverloadProbeData, verdict: ProbeVerdict) -> OverloadProbeResultData {
    OverloadProbeResultData {
        sequence_id: probe.sequence_id.clone(),
        probe_id: probe.probe_id,
        outcome: verdict.outcome,
        status: verdict.status,
        detail: verdict.detail.into_bytes(),
    }
}

#[cfg(test)]
mod tests {
    //! The probe's pure rules, and its sequence lookup on the real tracker.
    //! No mocks: the network half runs against the scenario server in
    //! `tests/overload_probe.rs`. The one stand-in is the stalled upstream of
    //! `a_hung_upstream_is_failed_when_the_bound_runs_out`, a bare local
    //! listener that answers nothing (or starts a stream and stops), since a
    //! provider that hangs cannot be produced on demand.

    use super::*;
    use crate::notification_socket::overload_hold_transports as transports;
    use crate::overload_sequence::{Delivered, HandOff};
    use serde_json::json;
    use std::time::UNIX_EPOCH;

    /// A Codex Responses request of the main conversation, as the proxy
    /// forwards it.
    fn codex_request() -> serde_json::Value {
        json!({
            "model": "gpt-5.1-codex",
            "instructions": "You are Codex.",
            "input": [
                {"type": "message", "role": "user",
                    "content": [{"type": "input_text", "text": "fix the bug"}]},
                {"type": "function_call_output", "call_id": "c1", "output": "ok"}
            ],
            "tools": [{"type": "function", "name": "shell"}],
            "tool_choice": "auto",
            "parallel_tool_calls": true,
            "previous_response_id": "resp_prev",
            "prompt_cache_key": "conversation-1",
            "include": ["reasoning.encrypted_content"],
            "max_output_tokens": 4096,
            "store": false,
            "stream": true,
            "reasoning": {"effort": "high", "summary": "auto"},
            "text": {"verbosity": "low"}
        })
    }

    fn ping_input() -> serde_json::Value {
        json!([{"type": "message", "role": "user",
            "content": [{"type": "input_text", "text": "ping"}]}])
    }

    /// The probe keeps what the provider needs to accept a request of the
    /// session's model in its mode, and nothing of the conversation: no
    /// tools, no previous response, no cache key, no output limit.
    #[test]
    fn the_probe_request_keeps_the_model_and_mode_and_drops_the_conversation() {
        let body = probe_request_body(&codex_request()).expect("a probe body");
        assert_eq!(
            body,
            json!({
                "model": "gpt-5.1-codex",
                "instructions": "You are Codex.",
                "store": false,
                "stream": true,
                "reasoning": {"effort": "high", "summary": "auto"},
                "input": ping_input(),
            })
        );
        for dropped in [
            "tools",
            "tool_choice",
            "previous_response_id",
            "prompt_cache_key",
            "include",
            "max_output_tokens",
        ] {
            assert!(body.get(dropped).is_none(), "{dropped} is dropped");
        }
    }

    /// A WebSocket turn's `response.create` is probed over HTTPS: its frame
    /// type and `generate` go, and the probe streams.
    #[test]
    fn a_websocket_turn_is_probed_as_a_streamed_http_request() {
        let create = json!({
            "type": "response.create",
            "model": "gpt-5.5",
            "instructions": "You are Codex.",
            "input": [{"type": "message", "role": "user",
                "content": [{"type": "input_text", "text": "go on"}]}],
            "previous_response_id": "resp_9",
            "generate": true,
            "store": false
        });
        assert_eq!(
            probe_request_body(&create).expect("a probe body"),
            json!({
                "model": "gpt-5.5",
                "instructions": "You are Codex.",
                "store": false,
                "stream": true,
                "input": ping_input(),
            })
        );
        assert_eq!(probe_request_body(&json!({"input": []})), None, "no model");
        assert_eq!(probe_request_body(&json!("text")), None, "not an object");
    }

    /// The template loses the original body's length and coding and the
    /// agent's accepted codings, keeps the credential, and does not show it.
    #[test]
    fn the_template_keeps_the_credential_and_redacts_it() {
        let mut headers = HeaderMap::new();
        headers.insert(
            "authorization",
            HeaderValue::from_static("Bearer secret-token"),
        );
        headers.insert(CONTENT_ENCODING, HeaderValue::from_static("zstd"));
        headers.insert(CONTENT_LENGTH, HeaderValue::from_static("12345"));
        headers.insert(ACCEPT_ENCODING, HeaderValue::from_static("br, zstd"));
        let template = ProbeTemplate::new(
            reqwest::Client::new(),
            "https://chatgpt.com/backend-api/codex/responses".parse().expect("url"),
            headers,
            &codex_request(),
        )
        .expect("a template");
        assert_eq!(
            template.headers().get("authorization").expect("credential"),
            "Bearer secret-token"
        );
        assert_eq!(
            template.headers().get(CONTENT_TYPE).expect("type"),
            "application/json"
        );
        for gone in [CONTENT_ENCODING, CONTENT_LENGTH, ACCEPT_ENCODING] {
            assert!(template.headers().get(&gone).is_none(), "{gone} is dropped");
        }
        let shown = format!("{template:?}");
        assert!(
            !shown.contains("secret-token"),
            "Debug hides the credential: {shown}"
        );
        let body: serde_json::Value = serde_json::from_slice(template.body()).expect("json body");
        assert_eq!(body["input"], ping_input());
    }

    /// An HTTP error answer: the overload signal is the overload, anything
    /// else a failure that says what came back.
    #[test]
    fn an_error_answer_is_the_overload_only_when_it_names_it() {
        let overloaded = br#"{"error":{"type":"server_error","code":"server_is_overloaded","message":"at capacity"}}"#;
        assert_eq!(
            verdict_of_error_answer(503, overloaded),
            ProbeVerdict::overloaded(503, "server_is_overloaded")
        );
        let other = br#"{"error":{"code":"server_error","message":"boom"}}"#;
        let failed = verdict_of_error_answer(503, other);
        assert_eq!(failed.outcome, overload_probe_outcomes::FAILED);
        assert_eq!(failed.status, 503);
        assert!(failed.detail.contains("boom"), "{}", failed.detail);
        let unauthorized =
            verdict_of_error_answer(401, b"{\"error\":{\"message\":\"expired token\"}}");
        assert_eq!(
            (unauthorized.outcome, unauthorized.status),
            (overload_probe_outcomes::FAILED, 401)
        );
        let long = verdict_of_error_answer(500, "x ".repeat(1_000).as_bytes());
        assert_eq!(long.detail.chars().count(), MAX_DETAIL_CHARS);
    }

    fn sse(events: &[serde_json::Value]) -> Vec<u8> {
        events
            .iter()
            .map(|event| {
                format!(
                    "event: {}\ndata: {event}\n\n",
                    event["type"].as_str().unwrap_or("")
                )
            })
            .collect::<String>()
            .into_bytes()
    }

    fn created() -> serde_json::Value {
        json!({"type": "response.created", "response": {"id": "resp_1", "status": "in_progress"}})
    }

    /// The overload of a `200` stream arrives as a `response.failed` after
    /// `response.created`: a lifecycle event decides nothing, the overload is
    /// the overload, and the first output is a recovery, even split across
    /// reads.
    #[test]
    fn a_stream_is_decided_by_its_first_output_or_its_failure() {
        let overload = json!({"type": "response.failed", "response": {"id": "resp_1",
            "status": "failed", "error": {"code": "server_is_overloaded", "message": "at capacity"}}});
        let mut stream = ProbeStream::new(200);
        assert_eq!(
            stream.push(&sse(&[created()])),
            None,
            "response.created decides nothing"
        );
        assert_eq!(
            stream.push(&sse(&[overload])),
            Some(ProbeVerdict::overloaded(200, "server_is_overloaded"))
        );

        let delta = json!({"type": "response.output_text.delta", "item_id": "m", "output_index": 0,
            "content_index": 0, "delta": "pong"});
        let bytes = sse(&[created(), delta]);
        let mut stream = ProbeStream::new(200);
        let (first, second) = bytes.split_at(bytes.len() - 7);
        assert_eq!(stream.push(first), None, "the delta is not complete yet");
        assert_eq!(stream.push(second), Some(ProbeVerdict::recovered(200)));

        let completed = json!({"type": "response.completed", "response": {"id": "resp_1", "status": "completed"}});
        assert_eq!(
            ProbeStream::new(200).push(&sse(&[created(), completed])),
            Some(ProbeVerdict::recovered(200)),
            "a turn that completes answered"
        );

        let failed = json!({"type": "response.failed", "response": {"id": "resp_1",
            "status": "failed", "error": {"code": "invalid_prompt", "message": "refused"}}});
        let verdict = ProbeStream::new(200).push(&sse(&[created(), failed])).expect("decided");
        assert_eq!(verdict.outcome, overload_probe_outcomes::FAILED);
        assert!(
            verdict.detail.contains("invalid_prompt"),
            "{}",
            verdict.detail
        );

        let mut ended = ProbeStream::new(200);
        assert_eq!(ended.push(&sse(&[created()])), None);
        assert_eq!(
            ended.finish().outcome,
            overload_probe_outcomes::FAILED,
            "no answer before the end"
        );
    }

    fn handoff() -> Delivered {
        Delivered::HandOff(HandOff {
            attempts: 1,
            waited: Duration::from_millis(10),
            retry_after_secs: 1,
            hold_started_at: None,
        })
    }

    fn template(model: &str) -> ProbeTemplate {
        ProbeTemplate::new(
            reqwest::Client::new(),
            "http://127.0.0.1:9/v1/responses".parse().expect("url"),
            HeaderMap::new(),
            &json!({"model": model}),
        )
        .expect("a template")
    }

    /// A probe finds the template of the open sequence it names, in its
    /// session; a sequence that ended, or was never open, is `no_sequence`;
    /// a side call's hand-off does not replace the main conversation's
    /// template; and the template goes when the sequence ends.
    #[test]
    fn a_probe_finds_the_template_of_its_open_sequence_only() {
        let sequences = OverloadHoldSequences::default();
        let now = UNIX_EPOCH + Duration::from_secs(1_000);
        assert_eq!(sequences.probe_template("never"), Err(NoSequence));
        sequences.refresh_probe_template("s", &[], template("gpt-main"));
        let opened = sequences
            .delivered("s", &[], transports::MITM_HTTP, handoff(), now)
            .expect("hand-off");
        let id = String::from_utf8(opened.sequence_id).expect("utf-8");
        let side = vec![("x-openai-subagent".to_string(), "review".to_string())];
        sequences.refresh_probe_template("s", &side, template("gpt-side"));
        assert_eq!(
            sequences.probe_template(&id).expect("open").as_deref(),
            Some(&template("gpt-main")),
            "the side call's hand-off kept the main template"
        );
        assert_eq!(sequences.probe_template("other"), Err(NoSequence));
        sequences.delivered("s", &[], transports::MITM_HTTP, Delivered::Answered, now);
        assert_eq!(sequences.probe_template(&id), Err(NoSequence), "it ended");
        let reopened = sequences
            .delivered("s", &[], transports::MITM_HTTP, handoff(), now)
            .expect("hand-off");
        let id = String::from_utf8(reopened.sequence_id).expect("utf-8");
        assert_eq!(
            sequences.probe_template(&id),
            Ok(None),
            "the ended sequence's template went with it"
        );
    }

    /// A probe of a sequence that is not open answers `no_sequence` without
    /// sending anything; one whose sequence has no template fails.
    #[tokio::test]
    async fn the_prober_answers_without_a_request_when_it_cannot_probe() {
        let sequences = OverloadHoldSequences::default();
        let prober = OverloadProber::new(sequences.clone());
        let probe = OverloadProbeData {
            sequence_id: b"gone".to_vec(),
            probe_id: 7,
        };
        let answer = prober.probe(&probe).await;
        assert_eq!(
            (
                answer.outcome,
                answer.probe_id,
                answer.sequence_id.as_slice()
            ),
            (overload_probe_outcomes::NO_SEQUENCE, 7, b"gone".as_slice())
        );
        let opened = sequences
            .delivered(
                "s",
                &[],
                transports::REWRITING_HTTP,
                handoff(),
                UNIX_EPOCH + Duration::from_secs(5),
            )
            .expect("hand-off");
        let answer = prober
            .probe(&OverloadProbeData {
                sequence_id: opened.sequence_id,
                probe_id: 8,
            })
            .await;
        assert_eq!(answer.outcome, overload_probe_outcomes::FAILED);
        assert_eq!(answer.probe_id, 8);
    }

    /// An upstream that accepts the probe and then says nothing, and one
    /// that starts a `200` stream with `response.created` and then stalls,
    /// are each `failed` once the prober's bound runs out: a hung provider
    /// never holds a probe, or the recorder's wake, open. The upstream is a
    /// bare local listener, not a mock of the provider: a stall is the
    /// absence of an answer, which no real provider produces on demand.
    #[tokio::test]
    async fn a_hung_upstream_is_failed_when_the_bound_runs_out() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        const BOUND: Duration = Duration::from_millis(300);
        for stall_after_created in [false, true] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
            let address = listener.local_addr().expect("address");
            let upstream = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.expect("accept");
                let mut request = vec![0u8; 16 * 1024];
                let _ = socket.read(&mut request).await;
                if stall_after_created {
                    let event = "event: response.created\ndata: {\"type\":\"response.created\",\"response\":{\"id\":\"r\"}}\n\n";
                    let head = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n{:x}\r\n{event}\r\n",
                        event.len()
                    );
                    socket.write_all(head.as_bytes()).await.expect("write");
                    socket.flush().await.expect("flush");
                }
                // Hold the connection open, answering nothing more.
                tokio::time::sleep(Duration::from_secs(30)).await;
                drop(socket);
            });
            let template = ProbeTemplate::new(
                reqwest::Client::new(),
                format!("http://{address}/v1/responses").parse().expect("url"),
                HeaderMap::new(),
                &json!({"model": "gpt-main"}),
            )
            .expect("a template");
            let started = std::time::Instant::now();
            let verdict = send_probe(&template, BOUND).await;
            let waited = started.elapsed();
            assert_eq!(
                (verdict.outcome, verdict.status),
                (overload_probe_outcomes::FAILED, 0),
                "stall after created: {stall_after_created}: {verdict:?}"
            );
            assert!(
                verdict.detail.contains("did not decide"),
                "{}",
                verdict.detail
            );
            assert!(
                waited >= BOUND && waited < Duration::from_secs(10),
                "bounded by the configured wait: {waited:?}"
            );
            upstream.abort();
        }
    }
}
