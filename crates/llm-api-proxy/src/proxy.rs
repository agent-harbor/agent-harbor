// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Core proxy logic for routing and processing LLM API requests

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::RwLock;

use crate::account_limits::{AccountLimitRecorder, AccountLimitWindows};
use crate::rate_limit_wait::{
    RateLimitWaitPolicy, RateLimitWaitSettings, SessionAccountBinding, SessionAccountLedger,
    unix_now_ms,
};
use crate::{
    browser_backend::BrowserBackendPool,
    config::{AuthMode, BrowserBackendConfig, ProviderConfig, ProxyConfig},
    converters::{self, ApiFormat},
    error::{Error, Result},
    metrics::MetricsCollector,
    openai_responses_types::ResponsesRequest,
    routing::DynamicRouter,
    scenario::ScenarioPlayer,
    subscription_mode,
};
use ah_domain_types::AgentSoftware;
use anthropic_ai_sdk::types::message as anthropic;
use async_openai::types as openai;

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use tracing::{debug, info, warn};

const TRANSIENT_PROVIDER_RETRY_LIMIT: u32 = 2;
const TRANSIENT_PROVIDER_RETRY_BASE_DELAY_MS: u64 = 100;

/// Maximum cumulative wait the proxy will hold a single request across
/// upstream capacity-overload retries. Caps the duration of the "hide a 429
/// storm from the agent" behavior. Chosen to fit comfortably under the
/// Anthropic SDK's default request timeout (~600s) while still covering the
/// vast majority of capacity-throttle episodes.
const OVERLOAD_RETRY_BUDGET: Duration = Duration::from_secs(300);

/// Hard cap on the number of overload retry attempts within the budget. A
/// defense-in-depth check against pathological cases where each upstream
/// response asks for a sub-second wait; pairs with the wall-clock budget
/// above per the Anti-Halting spec's "bounded loops with wall-clock
/// deadlines" invariant.
const OVERLOAD_RETRY_MAX_ATTEMPTS: u32 = 10;

/// Wait used between retries when the upstream returned an overload-shape
/// 429 without a `Retry-After` header. Six attempts at this interval cover
/// the 180s window we promise for header-less overloads.
const OVERLOAD_FIXED_WAIT_NO_HEADER: Duration = Duration::from_secs(30);

/// How many times one request is held in flight through rate/usage-limit
/// wait-outs (`RAR5`) before the switcher parks the session instead: a
/// provider whose reset passes without lifting the limit must not keep the
/// agent's request open indefinitely. The cumulative hold is also bounded by
/// the agent's client hold limit.
const RATE_LIMIT_MAX_HOLDS_PER_REQUEST: u32 = 2;

/// Internal marker on the headers of an [`Error::Provider`] that
/// `send_provider_request_absorbing_overload` handed over at the end of its
/// overload budget, so the credential-switching loop does not retry it
/// again. Never sent to the agent: the error relay copies only the
/// content type and `Retry-After`.
///
/// Its value is the hand-off itself ([`encode_overload_handoff`]), which the
/// transport handler reads back ([`overload_handoff_of_error`]) to publish the
/// held sequence's notice once it has relayed the error
/// (`crate::overload_sequence`).
const OVERLOAD_HANDOFF_MARKER: &str = "x-agent-harbor-overload-handoff";

/// The [`OVERLOAD_HANDOFF_MARKER`] value of a hand-off:
/// `attempts;waited_ms;retry_after_secs;hold_started_at_ns` (the last 0 when
/// the hold began with the hand-off).
fn encode_overload_handoff(handoff: &crate::overload_sequence::HandOff) -> String {
    let hold_started_at_ns = handoff
        .hold_started_at
        .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |since| since.as_nanos());
    format!(
        "{};{};{};{hold_started_at_ns}",
        handoff.attempts,
        handoff.waited.as_millis(),
        handoff.retry_after_secs
    )
}

/// The overload hand-off an [`Error::Provider`] carries, when
/// `send_provider_request_absorbing_overload` handed it over at the end of
/// its budget; `None` for every other error.
pub fn overload_handoff_of_error(error: &Error) -> Option<crate::overload_sequence::HandOff> {
    let Error::Provider { headers, .. } = error else {
        return None;
    };
    let mut fields = headers.get(OVERLOAD_HANDOFF_MARKER)?.split(';');
    let mut next = || fields.next().and_then(|field| field.parse::<u64>().ok());
    let attempts = u32::try_from(next()?).ok()?;
    let waited = Duration::from_millis(next()?);
    let retry_after_secs = next()?;
    let hold_started_at = next()
        .filter(|ns| *ns > 0)
        .map(|ns| std::time::UNIX_EPOCH + Duration::from_nanos(ns));
    Some(crate::overload_sequence::HandOff {
        attempts,
        waited,
        retry_after_secs,
        hold_started_at,
    })
}

/// The per-request overload state `send_provider_request_absorbing_overload`
/// works with: the request's one overload budget (shared with the
/// credential-switching loop's 429/529 capacity hold) and the wait and
/// prevented-halt accounting each absorbed overload feeds.
struct OverloadAccounting<'a> {
    budget: &'a mut crate::overload::OverloadRetry,
    timing: &'a mut RequestWaitTiming,
}

/// Copy headers from a reqwest response into a lowercase-keyed string map
/// suitable for [`ProviderResponse`]. Non-UTF-8 header values are silently
/// dropped — the proxy uses headers only for retry-after / rate-limit
/// signaling and observability, never for security decisions.
fn capture_response_headers(
    headers: &reqwest::header::HeaderMap,
) -> std::collections::HashMap<String, String> {
    let mut out = std::collections::HashMap::new();
    for (k, v) in headers {
        if let Ok(s) = v.to_str() {
            out.insert(k.as_str().to_ascii_lowercase(), s.to_string());
        }
    }
    out
}

/// The shape of the credential a provider presents, which, with the agent,
/// decides the limit provider of the account it serves
/// (`ah_account_limits::limit_provider_for`; Account Limits Dashboard AL2).
/// A browser-backend provider presents no credential to an API, so it has
/// none.
fn provider_credential_shape(
    provider: &ProviderInfo,
) -> Option<ah_account_limits::CredentialShape> {
    use ah_account_limits::{CredentialAuth, CredentialFamily};
    let family = if provider.name.eq_ignore_ascii_case("openrouter") {
        CredentialFamily::OpenRouter
    } else {
        match provider.api_format {
            ApiFormat::Anthropic => CredentialFamily::Anthropic,
            ApiFormat::OpenAI | ApiFormat::OpenAIResponses => CredentialFamily::OpenAi,
        }
    };
    let auth = match provider.auth_mode {
        AuthMode::ApiKey => CredentialAuth::ApiKey,
        AuthMode::OAuthSubscription => CredentialAuth::OAuthSubscription,
        AuthMode::BearerToken => CredentialAuth::BearerToken,
        AuthMode::BrowserBackend => return None,
    };
    Some(ah_account_limits::CredentialShape { family, auth })
}

/// Parse `Retry-After` from a response header map. Honors the integer-seconds
/// form (RFC 7231 §7.1.3); the HTTP-date form is rare in API responses and
/// left unsupported. Returns `None` when the header is absent or malformed.
fn retry_after_from_headers(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    let value = headers.get("retry-after")?.to_str().ok()?;
    let secs: u64 = value.trim().parse().ok()?;
    Some(Duration::from_secs(secs))
}

/// Decide whether an upstream error response represents a transient capacity
/// overload that the proxy should wait out and retry, rather than surface to
/// the agent. Returns the duration to sleep before the next attempt, or
/// `None` if the error is not overload-shaped and should be handled by the
/// existing credential-switching / propagation paths.
///
/// Recognized signals:
/// - HTTP 529 (Anthropic-style overload) — always retry, honoring
///   `Retry-After` if present, else the fixed wait.
/// - HTTP 503 with `Retry-After` — retry, honoring the header.
/// - HTTP 429 with `Retry-After` — fleet capacity throttle (per-account
///   quotas typically respond with a JSON body indicating quota, parsed
///   here via the body signature; capacity throttles include the header).
/// - HTTP 429 whose body matches the well-known Anthropic capacity-overload
///   signature `"Server is temporarily limiting requests"` — retry with the
///   fixed wait (this is the exact failure mode observed in production
///   Claude Code sessions; the upstream does not include `Retry-After`).
pub fn overload_retry_wait(
    status: u16,
    body: &str,
    retry_after: Option<Duration>,
) -> Option<Duration> {
    let fixed = OVERLOAD_FIXED_WAIT_NO_HEADER;
    match status {
        529 => Some(retry_after.unwrap_or(fixed)),
        503 => retry_after,
        429 => {
            let lower = body.to_lowercase();
            // Per-account quota errors: leave to credential switching.
            // Match on phrases that are specific to per-account limits.
            // (Earlier the broader "limit exceeded" substring caught
            // legitimate capacity-overload bodies whose error type was
            // `rate_limit_exceeded`, defeating the overload path.)
            if lower.contains("quota")
                || lower.contains("requests per day")
                || lower.contains("requests per minute")
                || lower.contains("monthly limit")
                || lower.contains("token usage limit")
                || lower.contains("tokens per day")
                || lower.contains("tokens per minute")
            {
                return None;
            }
            if retry_after.is_some() {
                return retry_after;
            }
            // Anthropic capacity overload signature (no Retry-After in
            // practice). The exact upstream phrasing observed in
            // production session logs.
            if lower.contains("server is temporarily limiting requests") {
                return Some(fixed);
            }
            None
        }
        _ => None,
    }
}

/// The endpoint (relative to the provider's `/v1` base) a request is posted
/// to by [`LlmApiProxy::send_provider_request`].
///
/// Anthropic providers serve `/v1/messages`. An OpenAI-compatible provider
/// serves the endpoint of the agent's own wire format: the request payload is
/// passed through unconverted, so a Responses request
/// (<https://platform.openai.com/docs/api-reference/responses/create>) goes to
/// `/v1/responses` and a Chat Completions one to `/v1/chat/completions`.
fn upstream_path_suffix(provider_format: ApiFormat, client_format: ApiFormat) -> &'static str {
    match (provider_format, client_format) {
        (ApiFormat::Anthropic, _) => "messages",
        (ApiFormat::OpenAI | ApiFormat::OpenAIResponses, ApiFormat::OpenAIResponses) => "responses",
        (ApiFormat::OpenAI | ApiFormat::OpenAIResponses, _) => "chat/completions",
    }
}

/// The URL a request of the agent's `client_format` goes to at `provider`
/// when the proxy sends it with the provider's own key (neither a
/// subscription login, a browser backend nor OpenRouter).
fn plain_provider_url(provider: &ProviderInfo, client_format: ApiFormat) -> String {
    let path_suffix = upstream_path_suffix(provider.api_format, client_format);
    if provider.base_url.contains("/v1") || provider.base_url.ends_with('/') {
        format!(
            "{}{}",
            provider.base_url.trim_end_matches('/').to_string() + "/",
            path_suffix,
        )
    } else {
        format!("{}/v1/{}", provider.base_url, path_suffix)
    }
}

/// The credential header [`outbound_provider_headers`] sets for `provider`'s
/// own key, in the provider's format; `None` without a key.
fn plain_provider_credential(provider: &ProviderInfo) -> Option<(&'static str, String)> {
    provider.api_key.as_ref().map(|api_key| match provider.api_format {
        ApiFormat::OpenAI | ApiFormat::OpenAIResponses => {
            ("authorization", format!("Bearer {api_key}"))
        }
        ApiFormat::Anthropic => ("x-api-key", api_key.clone()),
    })
}

/// The headers of a request sent to the ChatGPT backend with `provider`'s
/// subscription login `api_key`, in the order they are set: the forged
/// client's own ([`subscription_mode::build_openai_chatgpt_headers`], under a
/// fresh session id), then the provider's configured headers except those
/// that would name another credential or client.
fn chatgpt_subscription_headers(provider: &ProviderInfo, api_key: &str) -> Vec<(String, String)> {
    let account_id = provider.headers.get("chatgpt-account-id").map(|s| s.as_str());
    let session_id = format!("session-{}", uuid::Uuid::new_v4());
    let mut headers: Vec<(String, String)> =
        subscription_mode::build_openai_chatgpt_headers(api_key, account_id, &session_id)
            .into_iter()
            .collect();
    headers.extend(
        provider
            .headers
            .iter()
            .filter(|(key, _)| {
                let key_lower = key.to_lowercase();
                key_lower != "authorization"
                    && key_lower != "chatgpt-account-id"
                    && key_lower != "user-agent"
            })
            .map(|(key, value)| (key.clone(), value.clone())),
    );
    headers
}

fn header_value_case_insensitive<'a>(
    headers: &'a HashMap<String, String>,
    wanted: &str,
) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(wanted))
        .map(|(_, value)| value.as_str())
}

fn bearer_token_from_headers(headers: &HashMap<String, String>) -> Option<String> {
    let value = header_value_case_insensitive(headers, "authorization")?;
    value
        .strip_prefix("Bearer ")
        .or_else(|| value.strip_prefix("bearer "))
        .map(str::to_string)
}

fn provider_api_key_from_headers(
    provider_name: &str,
    auth_mode: AuthMode,
    headers: &HashMap<String, String>,
) -> Option<String> {
    match auth_mode {
        AuthMode::OAuthSubscription | AuthMode::BearerToken => bearer_token_from_headers(headers),
        AuthMode::BrowserBackend => None,
        AuthMode::ApiKey => {
            if provider_name.eq_ignore_ascii_case("anthropic") {
                header_value_case_insensitive(headers, "x-api-key")
                    .or_else(|| header_value_case_insensitive(headers, "api-key"))
                    .map(str::to_string)
                    .or_else(|| bearer_token_from_headers(headers))
            } else {
                bearer_token_from_headers(headers)
                    .or_else(|| {
                        header_value_case_insensitive(headers, "x-api-key").map(str::to_string)
                    })
                    .or_else(|| {
                        header_value_case_insensitive(headers, "api-key").map(str::to_string)
                    })
            }
        }
    }
}

/// Whether `name` carries account identity (`RAR1`'s
/// [`crate::account_cache::ACCOUNT_BOUND_HEADERS`] plus the API-key headers of
/// Google and Azure-style providers).
fn is_account_bound_header(name: &str) -> bool {
    crate::account_cache::ACCOUNT_BOUND_HEADERS
        .iter()
        .chain(["x-goog-api-key", "api-key"].iter())
        .any(|bound| bound.eq_ignore_ascii_case(name))
}

/// `current` provider headers re-pointed at `credential`'s account: every
/// account-bound header is dropped and replaced by the credential's own, so a
/// switch never leaves the previous account's `chatgpt-account-id` (or
/// organization) beside the new bearer, while non-account headers are kept.
fn headers_with_credential(
    current: &HashMap<String, String>,
    credential: &CredentialSet,
) -> HashMap<String, String> {
    let mut headers: HashMap<String, String> = current
        .iter()
        .filter(|(name, _)| !is_account_bound_header(name))
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    headers.extend(credential.headers.iter().map(|(name, value)| (name.clone(), value.clone())));
    headers
}

/// The code the base-URL proxy refuses a subscription request with when the
/// session lacks the cloaking permission
/// (`specs/3rd-Party-Agents/Credential-Switching.md` § Configuration flags
/// (ACS-M2), decision Q3). `ah agent start` refuses such a launch with the
/// same code before the agent starts.
pub const LLM_PROXY_CLOAKING_DISABLED: &str = "llm_proxy_cloaking_disabled";

/// Whether `name` is a header of the client's connection to the proxy or of
/// its body's framing, which never describes the request to the provider:
/// the hop-by-hop headers of RFC 9110 § 7.6.1
/// (<https://www.rfc-editor.org/rfc/rfc9110#section-7.6.1>), `host`, the
/// WebSocket handshake (RFC 6455 § 4.1), the body's `content-length` and
/// `content-type` (the proxy sets its own for the body it sends), and
/// `accept-encoding`: forwarding the client's would make the proxy's HTTP
/// client stop decoding the answer, which the proxy then reads as text.
pub fn is_connection_or_framing_header(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    matches!(
        name.as_str(),
        "host"
            | "connection"
            | "keep-alive"
            | "te"
            | "trailer"
            | "trailers"
            | "transfer-encoding"
            | "upgrade"
            | "expect"
            | "content-length"
            | "content-type"
            | "content-encoding"
            | "accept-encoding"
    ) || name.starts_with("proxy-")
        || name.starts_with("sec-websocket-")
}

/// The beta a Responses WebSocket handshake names in `OpenAI-Beta` (Codex
/// sends `responses_websockets=2026-02-06`, `codex-rs/core/src/client.rs`;
/// an older build `responses_websockets_v2`): it describes the socket, and
/// says nothing of an HTTP request.
const RESPONSES_WEBSOCKET_BETA: &str = "responses_websockets";

/// One header of a WebSocket handshake as it goes on an HTTP request the
/// proxy makes from that handshake's headers (the MITM's provider probe of a
/// Responses WebSocket turn, `specs/Halt-Discovery.md` → "The probe
/// request"): `None` when the header describes only the connection or the
/// socket, and otherwise the value to send.
///
/// The connection's and the WebSocket handshake's own headers are
/// [`is_connection_or_framing_header`]'s, the list the request-rewriting
/// proxy drops from what an agent sent it. The Responses WebSocket's beta is
/// the one header of the handshake that names the WebSocket in its value:
/// it is dropped from `OpenAI-Beta`, which keeps any other beta it names.
pub fn http_header_from_websocket_handshake(name: &str, value: &str) -> Option<String> {
    if is_connection_or_framing_header(name) {
        return None;
    }
    if !name.eq_ignore_ascii_case("openai-beta") {
        return Some(value.to_string());
    }
    let kept: Vec<&str> = value
        .split(',')
        .map(str::trim)
        .filter(|beta| !beta.is_empty() && !beta.starts_with(RESPONSES_WEBSOCKET_BETA))
        .collect();
    (!kept.is_empty()).then(|| kept.join(", "))
}

/// Whether `name` is an account the agent claims or a session it carries
/// that is not the proxy's to send on: the OpenAI account, organization and
/// project (`chatgpt-account-id`, `openai-organization`, `openai-project`;
/// <https://platform.openai.com/docs/api-reference/authentication>) and
/// `cookie`. The proxy sends its own account's credential, so the agent's
/// claims would describe another account beside it.
fn is_agent_account_claim(name: &str) -> bool {
    [
        "chatgpt-account-id",
        "openai-organization",
        "openai-project",
        "cookie",
    ]
    .iter()
    .any(|claim| claim.eq_ignore_ascii_case(name))
}

/// Whether `name` is one of the proxy's own control headers (`x-ah-*`,
/// `x-scenario-*`), which scenario playback and the proxy's handlers set and
/// read internally and which describe nothing to a provider or a backend.
pub fn is_proxy_control_header(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.starts_with("x-ah-") || name.starts_with("x-scenario-")
}

/// The agent's request headers as the HTTP routes hand them to the proxy:
/// every header except those of the connection itself and the proxy's own
/// control headers (`x-ah-*`, `x-scenario-*`, which only the proxy may set),
/// names lowercased. The proxy reads the session key and the conversation
/// identity from them, and forwards the rest to the provider with only the
/// credential replaced (`specs/3rd-Party-Agents/Credential-Switching.md`
/// § Configuration flags (ACS-M2), decision Q6). A repeated header is joined
/// with `, ` (RFC 9110 § 5.3,
/// <https://www.rfc-editor.org/rfc/rfc9110#section-5.3>), `cookie` with `; `
/// (RFC 6265 § 5.4). A value that is not visible ASCII is skipped.
pub fn request_headers_for_proxy(headers: &axum::http::HeaderMap) -> HashMap<String, String> {
    let mut result: HashMap<String, String> = HashMap::new();
    for (name, value) in headers {
        let name = name.as_str();
        if is_connection_or_framing_header(name) || is_proxy_control_header(name) {
            continue;
        }
        let Ok(value) = value.to_str() else {
            continue;
        };
        let separator = if name == "cookie" { "; " } else { ", " };
        result
            .entry(name.to_string())
            .and_modify(|joined| {
                joined.push_str(separator);
                joined.push_str(value);
            })
            .or_insert_with(|| value.to_string());
    }
    result
}

/// Whether two wire formats are the same API, so that a request in the one
/// is the agent's own request to a provider of the other. OpenAI's Chat
/// Completions and Responses APIs are one provider API family.
fn same_wire_family(left: ApiFormat, right: ApiFormat) -> bool {
    matches!(
        (left, right),
        (ApiFormat::Anthropic, ApiFormat::Anthropic)
            | (
                ApiFormat::OpenAI | ApiFormat::OpenAIResponses,
                ApiFormat::OpenAI | ApiFormat::OpenAIResponses,
            )
    )
}

/// The agent's own request headers that the base-URL proxy forwards to
/// `provider` (decision Q6; review row 10 of
/// `specs/3rd-Party-Agents/Credential-Substitution-Review.md`).
///
/// The proxy replaces only the credential, so it drops what is the agent's
/// credential or account here (its key is the session key, and the account
/// it claims is not the one the proxy sends): every account-bound header
/// ([`is_account_bound_header`]) and every account claim
/// ([`is_agent_account_claim`]). It drops the connection's and the body's
/// own headers ([`is_connection_or_framing_header`]) and the proxy's own
/// control headers ([`is_proxy_control_header`]). It drops every W3C trace
/// context header, Agent Harbor's internal `ah-traceparent` included
/// ([`ah_otel::trace_context::is_trace_context_header`]): the proxy consumes
/// the internal one to parent its LLM span, and neither Agent Harbor's trace
/// ids nor the agent's own may reach a provider
/// (`specs/OpenTelemetry-Observability-Export.md` § "Trace Context Isolation
/// from Upstream LLM Providers").
///
/// Nothing is forwarded when the request is not the agent's own for this
/// provider: a different wire format (the proxy then sends a request the
/// agent did not shape), or a credential the proxy sends by its own path
/// (a subscription login is cloaked, a browser backend has no HTTP request).
fn forwardable_client_headers(
    client_headers: &HashMap<String, String>,
    client_format: ApiFormat,
    provider: &ProviderInfo,
) -> Vec<(String, String)> {
    if !same_wire_family(client_format, provider.api_format)
        || !matches!(provider.auth_mode, AuthMode::ApiKey | AuthMode::BearerToken)
    {
        return Vec::new();
    }
    let mut forwarded: Vec<(String, String)> = client_headers
        .iter()
        .filter(|(name, _)| {
            !is_account_bound_header(name)
                && !is_agent_account_claim(name)
                && !is_connection_or_framing_header(name)
                && !is_proxy_control_header(name)
                && !ah_otel::trace_context::is_trace_context_header(name)
        })
        .map(|(name, value)| (name.to_ascii_lowercase(), value.clone()))
        .collect();
    // A stable order, so the same request is sent the same way each time.
    forwarded.sort();
    forwarded
}

/// The headers of a request to `provider`: the agent's forwarded headers,
/// then the provider's configured headers over them, then `credential` over
/// both. A later layer **replaces** a same-named header of an earlier one,
/// so the request carries exactly one credential, the account's, and the
/// configured headers win over the agent's (decision Q6). A header that is
/// not a valid HTTP header is skipped.
fn outbound_provider_headers(
    provider: &ProviderInfo,
    credential: Option<(&str, String)>,
) -> reqwest::header::HeaderMap {
    use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};

    fn parse(name: &str, value: &str) -> Option<(HeaderName, HeaderValue)> {
        Some((
            HeaderName::from_bytes(name.as_bytes()).ok()?,
            HeaderValue::from_str(value).ok()?,
        ))
    }

    let mut headers = HeaderMap::new();
    for (name, value) in &provider.client_headers {
        if let Some((name, value)) = parse(name, value) {
            headers.append(name, value);
        }
    }
    for (name, value) in &provider.headers {
        if let Some((name, value)) = parse(name, value) {
            headers.insert(name, value);
        }
    }
    if let Some((name, value)) = credential {
        if let Some((name, value)) = parse(name, &value) {
            headers.insert(name, value);
        }
    }
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    headers
}

/// The proxy's answer to a subscription request of a session without the
/// cloaking permission: `403` with [`LLM_PROXY_CLOAKING_DISABLED`], in the
/// client's own error shape, so the agent reports it instead of retrying.
/// It names no credential.
fn cloaking_disabled_response(provider: &ProviderInfo, client_format: ApiFormat) -> ProxyResponse {
    let message = format!(
        "{LLM_PROXY_CLOAKING_DISABLED}: provider {} is configured with a subscription login, \
         which this proxy can send only by making the request look like another client \
         (cloaking), and the session does not allow cloaking",
        provider.name
    );
    let payload = match client_format {
        ApiFormat::Anthropic => serde_json::json!({
            "type": "error",
            "error": {"type": "permission_error", "message": message}
        }),
        ApiFormat::OpenAI | ApiFormat::OpenAIResponses => serde_json::json!({
            "error": {
                "message": message,
                "type": "permission_error",
                "code": LLM_PROXY_CLOAKING_DISABLED
            }
        }),
    };
    let mut headers = HashMap::new();
    headers.insert("content-type".to_string(), "application/json".to_string());
    ProxyResponse::with_defaults(403, payload, headers, None)
}

fn provider_with_credential_set(
    provider: &ProviderInfo,
    credential: &CredentialSet,
) -> ProviderInfo {
    let mut next_provider = provider.clone();
    next_provider.headers = headers_with_credential(&provider.headers, credential);
    next_provider.api_key = provider_api_key_from_headers(
        &next_provider.name,
        next_provider.auth_mode,
        &next_provider.headers,
    );
    next_provider
}

fn credential_attempt_id(account_name: &str, headers: &HashMap<String, String>) -> String {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    let mut entries: Vec<(&String, &String)> = headers.iter().collect();
    entries.sort_by(|(left, _), (right, _)| {
        left.to_ascii_lowercase().cmp(&right.to_ascii_lowercase())
    });

    let mut hasher = DefaultHasher::new();
    account_name.hash(&mut hasher);
    for (key, value) in entries {
        key.to_ascii_lowercase().hash(&mut hasher);
        value.hash(&mut hasher);
    }

    format!("{account_name}:{:016x}", hasher.finish())
}

/// Provider definition for session preparation API
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct ProviderDefinition {
    /// Provider name (unique identifier)
    pub name: String,
    /// Base URL for the provider API
    pub base_url: String,
    /// Headers to include with each request (typically authorization)
    pub headers: HashMap<String, String>,
    /// Authentication mode for this provider.
    /// When set to `OAuthSubscription`, enables subscription credential proxying
    /// with special header injection and endpoint routing.
    /// When set to `BearerToken`, keeps provider-native routing and only
    /// extracts `Authorization: Bearer` from configured credential headers.
    #[serde(default)]
    pub auth_mode: AuthMode,
    /// Whether the session may send an `OAuthSubscription` credential under
    /// the forged client identity of [`crate::subscription_mode`]
    /// (cloaking; `specs/3rd-Party-Agents/Credential-Switching.md`
    /// § Configuration flags (ACS-M2), decision Q3). Absent, the proxy
    /// refuses such a request with `llm_proxy_cloaking_disabled`.
    #[serde(default)]
    pub cloaking: bool,
    /// Browser backend configuration (required when auth_mode is BrowserBackend).
    #[serde(default)]
    pub browser_backend: Option<BrowserBackendConfig>,
}

/// Credential set for a specific account.
///
/// When multiple credential sets are provided for a provider, the proxy can
/// switch between them on credential errors (401/403/429).
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct CredentialSet {
    /// Account name (for logging/identification)
    pub account_name: String,
    /// Headers containing authorization credentials
    pub headers: HashMap<String, String>,
    /// Priority within the provider (lower = higher priority, tried first)
    #[serde(default)]
    pub priority: u32,
}

/// Runtime source for credential alternates owned by Agent Harbor's registry.
///
/// Static `alternate_credentials` are useful at launch time, but they cannot see
/// accounts that are added, removed, reauthenticated, or disabled after the
/// agent process starts. When this source is present the proxy reloads active
/// accounts from the credentials registry immediately before it rotates
/// credentials for a provider.
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct DynamicCredentialSource {
    /// Agent type whose credential accounts should be scanned.
    pub agent: AgentSoftware,
    /// The account selected as primary at session launch. It is excluded from
    /// dynamic alternates because the current provider config already contains
    /// the primary credentials.
    pub primary_account_name: String,
    /// Provider name expected by the prepared proxy provider.
    pub provider_name: String,
    /// Authentication mode required for compatible alternates.
    pub auth_mode: AuthMode,
    /// Concrete credentials storage directory to read on each refresh.
    pub credentials_storage_path: PathBuf,
    /// Native credential file in the AH-managed home for the launch's primary
    /// account. Third-party agents may refresh subscription tokens there while
    /// a session is running; the proxy checks this file before rotating away
    /// from the primary account.
    #[serde(default)]
    pub primary_credential_path: Option<PathBuf>,
    /// The account labels the session's repository LLM policy permits
    /// (`RAR-AREQ4`), set by the launcher from the session's
    /// `EffectiveRepoLlmPolicy`. `None` is unrestricted; `Some` confines every
    /// reload to these accounts, so an account added to `accounts.toml`
    /// mid-session, or an existing one the governed repositories exclude, is
    /// never loaded as an alternate.
    #[serde(default)]
    pub permitted_accounts: Option<Vec<String>>,
    /// The session policy's `preferred-accounts`, best first (`RAR5`):
    /// reloaded alternates are ranked by it before their registry order.
    #[serde(default)]
    pub preferred_accounts: Vec<String>,
}

impl DynamicCredentialSource {
    /// Whether the session's repository policy lets `account_name` receive its
    /// requests.
    fn permits_account(&self, account_name: &str) -> bool {
        self.permitted_accounts
            .as_ref()
            .is_none_or(|permitted| permitted.iter().any(|name| name == account_name))
    }

    /// The `preferred-accounts` tier of `account_name` (lower is preferred).
    fn preference_tier(&self, account_name: &str) -> usize {
        self.preferred_accounts
            .iter()
            .position(|name| name == account_name)
            .unwrap_or(self.preferred_accounts.len())
    }

    async fn load_primary_home_credential(
        &self,
        credentials_config: &ah_credentials::CredentialsConfig,
        primary_account: &ah_credentials::Account,
    ) -> Result<Option<CredentialSet>> {
        let Some(path) = &self.primary_credential_path else {
            return Ok(None);
        };

        let bytes = match tokio::fs::read(path).await {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                warn!(
                    account = %primary_account.name,
                    agent = ?primary_account.agent,
                    path = %path.display(),
                    error = %error,
                    "Could not read primary credential from AH-managed agent home"
                );
                return Ok(None);
            }
        };

        let credentials: serde_json::Value = match serde_json::from_slice(&bytes) {
            Ok(credentials) => credentials,
            Err(error) => {
                warn!(
                    account = %primary_account.name,
                    agent = ?primary_account.agent,
                    path = %path.display(),
                    error = %error,
                    "Skipping primary agent-home credential because it is not valid JSON"
                );
                return Ok(None);
            }
        };

        let registry_credentials = ah_credentials::storage::read_account_credentials(
            credentials_config,
            primary_account,
            None,
        )
        .await
        .ok();
        let registry_path = ah_credentials::storage::credential_file_path(
            credentials_config,
            &primary_account.name,
            &primary_account.agent,
            primary_account.encrypted,
        )
        .ok();
        let home_is_newer_than_registry = match registry_path.as_ref() {
            Some(registry_path) => {
                let home_mtime = tokio::fs::metadata(path)
                    .await
                    .ok()
                    .and_then(|metadata| metadata.modified().ok());
                let registry_mtime = tokio::fs::metadata(registry_path)
                    .await
                    .ok()
                    .and_then(|metadata| metadata.modified().ok());
                matches!((home_mtime, registry_mtime), (Some(home), Some(registry)) if home > registry)
            }
            None => true,
        };

        if registry_credentials
            .as_ref()
            .is_some_and(|registry_credentials| registry_credentials != &credentials)
            && !home_is_newer_than_registry
        {
            warn!(
                account = %primary_account.name,
                agent = ?primary_account.agent,
                path = %path.display(),
                "Skipping primary agent-home credential because the registry credential is newer"
            );
            return Ok(None);
        }

        let Some((provider_name, credential_info)) =
            stored_credential_from_agent(primary_account.agent, &credentials)
        else {
            warn!(
                account = %primary_account.name,
                agent = ?primary_account.agent,
                path = %path.display(),
                "Skipping primary agent-home credential because its stored format is not proxy-compatible"
            );
            return Ok(None);
        };

        if !provider_name.eq_ignore_ascii_case(&self.provider_name)
            || credential_info.auth_mode != self.auth_mode
        {
            warn!(
                account = %primary_account.name,
                agent = ?primary_account.agent,
                path = %path.display(),
                primary_provider = %self.provider_name,
                account_provider = %provider_name,
                primary_auth_mode = ?self.auth_mode,
                account_auth_mode = ?credential_info.auth_mode,
                "Skipping primary agent-home credential because provider or auth mode differs from the active credential"
            );
            return Ok(None);
        }

        if primary_account.encrypted {
            warn!(
                account = %primary_account.name,
                agent = ?primary_account.agent,
                path = %path.display(),
                "Primary agent-home credentials are usable for this switch but cannot be re-imported into encrypted registry storage without a passphrase"
            );
        } else if home_is_newer_than_registry {
            if let Err(error) = ah_credentials::storage::write_account_credentials(
                credentials_config,
                primary_account,
                &credentials,
                None,
                None,
            )
            .await
            {
                warn!(
                    account = %primary_account.name,
                    agent = ?primary_account.agent,
                    path = %path.display(),
                    error = %error,
                    "Could not re-import primary agent-home credentials into the registry"
                );
            }
        }

        Ok(Some(CredentialSet {
            account_name: primary_account.name.clone(),
            headers: headers_for_stored_credential(&provider_name, &credential_info),
            priority: 0,
        }))
    }

    async fn load_alternate_credentials(&self) -> Result<Vec<CredentialSet>> {
        let credentials_config = ah_credentials::CredentialsConfig {
            storage_path: Some(self.credentials_storage_path.clone()),
            ..Default::default()
        };
        let registry = ah_credentials::AccountRegistry::new(credentials_config.clone());
        registry.load().await.map_err(|error| Error::Config {
            message: format!(
                "Failed to load credential registry from '{}': {error}",
                self.credentials_storage_path.display()
            ),
        })?;

        let mut alternates = Vec::new();
        // The primary account's refreshed home credential is an alternate only
        // while the policy still permits that account: a credential on disk is
        // never presented for an account the governed repositories exclude.
        if !self.permits_account(&self.primary_account_name) {
            warn!(
                account = %self.primary_account_name,
                agent = ?self.agent,
                "Not reloading the primary account's home credential because the session's repository LLM policy does not permit it"
            );
        } else if let Some(primary_account) = registry
            .active_accounts_for_agent(&self.agent)
            .await
            .into_iter()
            .find(|account| {
                account.name == self.primary_account_name && account.agent == self.agent
            })
        {
            if let Some(primary_credential) =
                self.load_primary_home_credential(&credentials_config, &primary_account).await?
            {
                alternates.push(primary_credential);
            }
        }

        for account in registry.active_accounts_for_agent(&self.agent).await {
            if account.name == self.primary_account_name && account.agent == self.agent {
                continue;
            }
            if !self.permits_account(&account.name) {
                info!(
                    account = %account.name,
                    agent = ?account.agent,
                    "Skipping dynamic credential candidate because the session's repository LLM policy does not permit it"
                );
                continue;
            }

            let credentials = match ah_credentials::storage::read_account_credentials(
                &credentials_config,
                &account,
                None,
            )
            .await
            {
                Ok(credentials) => credentials,
                Err(error) => {
                    warn!(
                        account = %account.name,
                        agent = ?account.agent,
                        error = %error,
                        "Skipping dynamic credential candidate because credentials could not be read"
                    );
                    continue;
                }
            };

            let Some((provider_name, credential_info)) =
                stored_credential_from_agent(account.agent, &credentials)
            else {
                warn!(
                    account = %account.name,
                    agent = ?account.agent,
                    "Skipping dynamic credential candidate because its stored format is not proxy-compatible"
                );
                continue;
            };

            if !provider_name.eq_ignore_ascii_case(&self.provider_name)
                || credential_info.auth_mode != self.auth_mode
            {
                warn!(
                    account = %account.name,
                    agent = ?account.agent,
                    primary_provider = %self.provider_name,
                    account_provider = %provider_name,
                    primary_auth_mode = ?self.auth_mode,
                    account_auth_mode = ?credential_info.auth_mode,
                    "Skipping dynamic credential candidate because provider or auth mode differs from the active credential"
                );
                continue;
            }

            alternates.push(CredentialSet {
                account_name: account.name,
                headers: headers_for_stored_credential(&provider_name, &credential_info),
                priority: (alternates.len() + 1) as u32,
            });
        }

        // Rank by `preferred-accounts` first, keeping the registry order within
        // a tier (`sort_by_key` is stable), then renumber priorities so the
        // session's priority sort preserves the ranking.
        alternates.sort_by_key(|credential| self.preference_tier(&credential.account_name));
        for (index, credential) in alternates.iter_mut().enumerate() {
            credential.priority = index as u32;
        }

        Ok(alternates)
    }
}

#[derive(Debug, Clone)]
struct StoredCredentialInfo {
    token: String,
    auth_mode: AuthMode,
    chatgpt_account_id: Option<String>,
}

impl StoredCredentialInfo {
    fn api_key(token: String) -> Self {
        Self {
            token,
            auth_mode: AuthMode::ApiKey,
            chatgpt_account_id: None,
        }
    }

    fn oauth_subscription(token: String) -> Self {
        Self {
            token,
            auth_mode: AuthMode::OAuthSubscription,
            chatgpt_account_id: None,
        }
    }

    fn bearer_token(token: String) -> Self {
        Self {
            token,
            auth_mode: AuthMode::BearerToken,
            chatgpt_account_id: None,
        }
    }

    fn with_chatgpt_account_id(mut self, account_id: String) -> Self {
        self.chatgpt_account_id = Some(account_id);
        self
    }
}

fn stored_credential_from_agent(
    agent_software: AgentSoftware,
    credentials: &serde_json::Value,
) -> Option<(String, StoredCredentialInfo)> {
    match agent_software {
        AgentSoftware::Claude => claude_stored_credential_info(credentials)
            .map(|credential| ("anthropic".into(), credential)),
        AgentSoftware::Codex => codex_stored_credential_info(credentials)
            .map(|credential| ("openai".into(), credential)),
        AgentSoftware::Gemini => gemini_stored_credential_info(credentials)
            .map(|credential| ("google".into(), credential)),
        AgentSoftware::Opencode => opencode_stored_credential_info(credentials),
        AgentSoftware::Qwen => {
            qwen_stored_credential_info(credentials).map(|credential| ("openai".into(), credential))
        }
        AgentSoftware::Goose => goose_stored_credential_info(credentials),
        AgentSoftware::CursorCli | AgentSoftware::Cursor => {
            cursor_stored_credential_info(credentials)
                .map(|credential| ("cursor".into(), credential))
        }
        AgentSoftware::Copilot => copilot_stored_credential_info(credentials)
            .map(|credential| ("github".into(), credential)),
        _ => None,
    }
}

fn claude_stored_credential_info(credentials: &serde_json::Value) -> Option<StoredCredentialInfo> {
    if let Some(token) = json_string_at(credentials, &["claudeAiOauth", "accessToken"]) {
        return Some(StoredCredentialInfo::oauth_subscription(token));
    }

    let token = json_string_at(credentials, &["api_key"])
        .or_else(|| json_string_at(credentials, &["apiKey"]))
        .or_else(|| json_string_at(credentials, &["ANTHROPIC_API_KEY"]))
        .or_else(|| json_string_at(credentials, &["primaryApiKey"]))?;

    if token.starts_with("sk-ant-oat01-") {
        Some(StoredCredentialInfo::oauth_subscription(token))
    } else {
        Some(StoredCredentialInfo::api_key(token))
    }
}

fn codex_stored_credential_info(credentials: &serde_json::Value) -> Option<StoredCredentialInfo> {
    if let Some(api_key) = json_string_at(credentials, &["OPENAI_API_KEY"])
        .or_else(|| json_string_at(credentials, &["api_key"]))
        .or_else(|| json_string_at(credentials, &["apiKey"]))
    {
        return Some(StoredCredentialInfo::api_key(api_key));
    }

    let auth_mode = json_string_at(credentials, &["auth_mode"]);
    let access_token = json_string_at(credentials, &["oauth", "access_token"])
        .or_else(|| json_string_at(credentials, &["tokens", "access_token"]))
        .or_else(|| json_string_at(credentials, &["access_token"]))
        .or_else(|| json_string_at(credentials, &["accessToken"]))?;

    if !auth_mode.as_deref().is_some_and(codex_auth_mode_is_chatgpt_subscription) {
        warn!(
            "Stored Codex OAuth credentials without a known ChatGPT auth_mode cannot be exchanged in the proxy; using subscription token directly"
        );
    }

    let mut credential = StoredCredentialInfo::oauth_subscription(access_token);
    if let Some(account_id) = json_string_at(credentials, &["chatgpt_account_id"])
        .or_else(|| json_string_at(credentials, &["oauth", "chatgpt_account_id"]))
        .or_else(|| json_string_at(credentials, &["oauth", "account_id"]))
        .or_else(|| json_string_at(credentials, &["tokens", "chatgpt_account_id"]))
        .or_else(|| json_string_at(credentials, &["tokens", "account_id"]))
    {
        credential = credential.with_chatgpt_account_id(account_id);
    }
    Some(credential)
}

fn codex_auth_mode_is_chatgpt_subscription(auth_mode: &str) -> bool {
    matches!(
        auth_mode,
        "oauth_subscription" | "chatgpt" | "chatgptAuthTokens"
    )
}

fn gemini_stored_credential_info(credentials: &serde_json::Value) -> Option<StoredCredentialInfo> {
    json_string_at(credentials, &["GEMINI_API_KEY"])
        .or_else(|| json_string_at(credentials, &["GOOGLE_API_KEY"]))
        .or_else(|| json_string_at(credentials, &["api_key"]))
        .or_else(|| json_string_at(credentials, &["apiKey"]))
        .map(StoredCredentialInfo::api_key)
}

fn opencode_stored_credential_info(
    credentials: &serde_json::Value,
) -> Option<(String, StoredCredentialInfo)> {
    if let Some(key) = json_string_at(credentials, &["OPENAI_API_KEY"])
        .or_else(|| json_string_at(credentials, &["openai", "api_key"]))
        .or_else(|| json_string_at(credentials, &["openai", "apiKey"]))
        .or_else(|| json_string_at(credentials, &["openai", "key"]))
        .or_else(|| json_string_at(credentials, &["providers", "openai", "api_key"]))
        .or_else(|| json_string_at(credentials, &["providers", "openai", "key"]))
    {
        return Some(("openai".into(), StoredCredentialInfo::api_key(key)));
    }

    if let Some(key) = json_string_at(credentials, &["ANTHROPIC_API_KEY"])
        .or_else(|| json_string_at(credentials, &["anthropic", "api_key"]))
        .or_else(|| json_string_at(credentials, &["anthropic", "apiKey"]))
        .or_else(|| json_string_at(credentials, &["anthropic", "key"]))
        .or_else(|| json_string_at(credentials, &["providers", "anthropic", "api_key"]))
        .or_else(|| json_string_at(credentials, &["providers", "anthropic", "key"]))
    {
        return Some(("anthropic".into(), StoredCredentialInfo::api_key(key)));
    }

    if let Some(key) = json_string_at(credentials, &["GOOGLE_API_KEY"])
        .or_else(|| json_string_at(credentials, &["GEMINI_API_KEY"]))
        .or_else(|| json_string_at(credentials, &["google", "api_key"]))
        .or_else(|| json_string_at(credentials, &["google", "apiKey"]))
        .or_else(|| json_string_at(credentials, &["google", "key"]))
        .or_else(|| json_string_at(credentials, &["gemini", "api_key"]))
        .or_else(|| json_string_at(credentials, &["gemini", "key"]))
        .or_else(|| json_string_at(credentials, &["providers", "google", "api_key"]))
        .or_else(|| json_string_at(credentials, &["providers", "google", "key"]))
    {
        return Some(("google".into(), StoredCredentialInfo::api_key(key)));
    }

    json_string_at(credentials, &["OPENCODE_API_KEY"])
        .or_else(|| json_string_at(credentials, &["api_key"]))
        .or_else(|| json_string_at(credentials, &["apiKey"]))
        .map(|key| ("openai".into(), StoredCredentialInfo::api_key(key)))
}

fn qwen_stored_credential_info(credentials: &serde_json::Value) -> Option<StoredCredentialInfo> {
    json_string_at(credentials, &["OPENAI_API_KEY"])
        .or_else(|| json_string_at(credentials, &["QWEN_API_KEY"]))
        .or_else(|| json_string_at(credentials, &["api_key"]))
        .or_else(|| json_string_at(credentials, &["apiKey"]))
        .or_else(|| json_string_at(credentials, &["security", "auth", "apiKey"]))
        .map(StoredCredentialInfo::api_key)
}

fn goose_stored_credential_info(
    credentials: &serde_json::Value,
) -> Option<(String, StoredCredentialInfo)> {
    if let Some(key) = json_string_at(credentials, &["OPENAI_API_KEY"])
        .or_else(|| json_string_at(credentials, &["GOOSE_OPENAI_API_KEY"]))
        .or_else(|| json_string_at(credentials, &["openai", "api_key"]))
        .or_else(|| json_string_at(credentials, &["openai", "apiKey"]))
        .or_else(|| json_string_at(credentials, &["openai", "key"]))
    {
        return Some(("openai".into(), StoredCredentialInfo::api_key(key)));
    }

    if let Some(key) = json_string_at(credentials, &["ANTHROPIC_API_KEY"])
        .or_else(|| json_string_at(credentials, &["GOOSE_ANTHROPIC_API_KEY"]))
        .or_else(|| json_string_at(credentials, &["anthropic", "api_key"]))
        .or_else(|| json_string_at(credentials, &["anthropic", "apiKey"]))
        .or_else(|| json_string_at(credentials, &["anthropic", "key"]))
    {
        return Some(("anthropic".into(), StoredCredentialInfo::api_key(key)));
    }

    if let Some(key) = json_string_at(credentials, &["GOOGLE_API_KEY"])
        .or_else(|| json_string_at(credentials, &["GEMINI_API_KEY"]))
        .or_else(|| json_string_at(credentials, &["GOOSE_GOOGLE_API_KEY"]))
        .or_else(|| json_string_at(credentials, &["GOOSE_GEMINI_API_KEY"]))
        .or_else(|| json_string_at(credentials, &["google", "api_key"]))
        .or_else(|| json_string_at(credentials, &["google", "apiKey"]))
        .or_else(|| json_string_at(credentials, &["google", "key"]))
        .or_else(|| json_string_at(credentials, &["gemini", "api_key"]))
        .or_else(|| json_string_at(credentials, &["gemini", "key"]))
    {
        return Some(("google".into(), StoredCredentialInfo::api_key(key)));
    }

    if let Some(key) = json_string_at(credentials, &["OPENROUTER_API_KEY"])
        .or_else(|| json_string_at(credentials, &["GOOSE_OPENROUTER_API_KEY"]))
        .or_else(|| json_string_at(credentials, &["openrouter", "api_key"]))
        .or_else(|| json_string_at(credentials, &["openrouter", "apiKey"]))
        .or_else(|| json_string_at(credentials, &["openrouter", "key"]))
    {
        return Some(("openrouter".into(), StoredCredentialInfo::api_key(key)));
    }

    let provider_name = goose_provider_hint(credentials).unwrap_or_else(|| "openai".to_string());
    json_string_at(credentials, &["GOOSE_PROVIDER__API_KEY"])
        .or_else(|| json_string_at(credentials, &["api_key"]))
        .or_else(|| json_string_at(credentials, &["apiKey"]))
        .map(|key| (provider_name, StoredCredentialInfo::api_key(key)))
}

fn cursor_stored_credential_info(credentials: &serde_json::Value) -> Option<StoredCredentialInfo> {
    if let Some(token) = json_string_at(credentials, &["accessToken"])
        .or_else(|| json_string_at(credentials, &["access_token"]))
        .or_else(|| json_string_at(credentials, &["cursorAuth", "accessToken"]))
        .or_else(|| json_string_at(credentials, &["cursorAuth/accessToken"]))
        .or_else(|| json_string_at(credentials, &["CURSOR_ACCESS_TOKEN"]))
    {
        return Some(StoredCredentialInfo::bearer_token(token));
    }

    json_string_at(credentials, &["apiKey"])
        .or_else(|| json_string_at(credentials, &["api_key"]))
        .or_else(|| json_string_at(credentials, &["cursorAuth", "apiKey"]))
        .or_else(|| json_string_at(credentials, &["cursorAuth/apiKey"]))
        .map(StoredCredentialInfo::api_key)
}

fn copilot_stored_credential_info(credentials: &serde_json::Value) -> Option<StoredCredentialInfo> {
    json_string_at(credentials, &["oauth_token"])
        .or_else(|| json_string_at(credentials, &["access_token"]))
        .or_else(|| json_string_at(credentials, &["github_token"]))
        .or_else(|| json_string_at(credentials, &["GITHUB_TOKEN"]))
        .or_else(|| copilot_token_from_config(credentials))
        .map(StoredCredentialInfo::bearer_token)
}

fn copilot_token_from_config(credentials: &serde_json::Value) -> Option<String> {
    let tokens = credentials.get("copilot_tokens")?.as_object()?;

    if let Some(login) = credentials.get("last_logged_in_user").and_then(|value| value.as_str()) {
        let key = format!("https://github.com:{login}");
        if let Some(token) = tokens
            .get(&key)
            .and_then(|value| value.as_str())
            .map(str::trim)
            .filter(|token| !token.is_empty())
        {
            return Some(token.to_string());
        }
    }

    if let Some(user) = credentials.get("last_logged_in_user").and_then(|value| value.as_object()) {
        if let Some(login) = user.get("login").and_then(|value| value.as_str()) {
            let host = user
                .get("host")
                .and_then(|value| value.as_str())
                .unwrap_or("https://github.com");
            let key = format!("{host}:{login}");
            if let Some(token) = tokens
                .get(&key)
                .and_then(|value| value.as_str())
                .map(str::trim)
                .filter(|token| !token.is_empty())
            {
                return Some(token.to_string());
            }
        }
    }

    if let Some(token) = credentials
        .get("logged_in_users")
        .and_then(|value| value.as_array())
        .into_iter()
        .flatten()
        .filter_map(|user| user.as_object())
        .find_map(|user| {
            let login = user.get("login").and_then(|value| value.as_str())?;
            let host = user
                .get("host")
                .and_then(|value| value.as_str())
                .unwrap_or("https://github.com");
            let key = format!("{host}:{login}");
            tokens
                .get(&key)
                .and_then(|value| value.as_str())
                .map(str::trim)
                .filter(|token| !token.is_empty())
                .map(str::to_string)
        })
    {
        return Some(token);
    }

    tokens
        .values()
        .filter_map(|value| value.as_str())
        .map(str::trim)
        .find(|token| !token.is_empty())
        .map(str::to_string)
}

fn goose_provider_hint(credentials: &serde_json::Value) -> Option<String> {
    let provider = json_string_at(credentials, &["GOOSE_PROVIDER"])
        .or_else(|| json_string_at(credentials, &["provider"]))
        .or_else(|| json_string_at(credentials, &["PROVIDER"]))?;

    match provider.to_ascii_lowercase().as_str() {
        "openai" => Some("openai".to_string()),
        "anthropic" | "claude" => Some("anthropic".to_string()),
        "google" | "gemini" => Some("google".to_string()),
        "openrouter" => Some("openrouter".to_string()),
        _ => None,
    }
}

fn json_string_at(credentials: &serde_json::Value, path: &[&str]) -> Option<String> {
    let mut value = credentials;
    for segment in path {
        value = value.get(*segment)?;
    }

    value
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn headers_for_stored_credential(
    provider_name: &str,
    credential_info: &StoredCredentialInfo,
) -> HashMap<String, String> {
    let mut headers = HashMap::new();

    match (provider_name, credential_info.auth_mode) {
        ("anthropic", AuthMode::ApiKey) => {
            headers.insert("x-api-key".to_string(), credential_info.token.clone());
        }
        ("google", AuthMode::ApiKey) => {
            headers.insert("x-goog-api-key".to_string(), credential_info.token.clone());
            headers.insert("x-api-key".to_string(), credential_info.token.clone());
        }
        _ => {
            headers.insert(
                "authorization".to_string(),
                format!("Bearer {}", credential_info.token),
            );
        }
    }

    if credential_info.auth_mode == AuthMode::OAuthSubscription {
        if let Some(account_id) = &credential_info.chatgpt_account_id {
            headers.insert("chatgpt-account-id".to_string(), account_id.clone());
        }
    }

    headers
}

/// Extended provider definition supporting multiple credential sets.
///
/// This extends `ProviderDefinition` to support M9 Strategy 3 (proxy switching).
/// When `alternate_credentials` is non-empty, the proxy can switch to them
/// on receiving 401/403/429 errors.
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct ExtendedProviderDefinition {
    /// Basic provider definition
    #[serde(flatten)]
    pub provider: ProviderDefinition,
    /// Alternate credential sets for failover
    #[serde(default)]
    pub alternate_credentials: Vec<CredentialSet>,
    /// Optional registry-backed source for refreshing alternate credentials at
    /// switch time.
    #[serde(default)]
    pub dynamic_credential_source: Option<DynamicCredentialSource>,
}

/// Model mapping for routing decisions
#[derive(Debug, Clone, serde::Deserialize)]
pub struct ModelMapping {
    /// Source model pattern to match (case-insensitive substring)
    pub source_pattern: String,
    /// Target provider name
    pub provider: String,
    /// Target model this mapping declares. Empty (or absent on the wire) means
    /// the requested model passes through unchanged. Routing reads only
    /// `source_pattern` and `provider`; the proxy does not rewrite the model.
    #[serde(default)]
    pub model: String,
}

/// Per-provider credential rotation state for M9 Strategy 3.
#[derive(Debug, Clone, Default)]
pub struct ProviderCredentialState {
    /// Current credential index (into the alternate_credentials list)
    /// 0 means using primary credentials from the provider config
    pub current_index: usize,
    /// Account label for the credential currently installed in the provider
    /// config. `None` means the original primary credential is still active.
    pub active_account_name: Option<String>,
    /// Number of credential switches during this session
    pub switch_count: u32,
    /// Whether all credentials have been exhausted for this provider
    pub exhausted: bool,
    /// Credential attempts that already produced a credential fault.
    ///
    /// The key includes the account label and a hash of the request headers, so
    /// reauthenticating the same account with fresh on-disk credentials can make
    /// it eligible again during a running session without exposing token values.
    pub failed_credential_ids: HashSet<String>,
}

/// Session-specific routing configuration
#[derive(Debug, Clone)]
pub struct SessionConfig {
    pub providers: HashMap<String, ProviderConfig>,
    pub model_mappings: Vec<ModelMapping>,
    pub default_provider: String,
    pub created_at: Instant,
    pub last_used: Instant,
    /// Alternate credentials per provider for M9 proxy switching.
    /// Maps provider name to list of credential sets.
    pub alternate_credentials: HashMap<String, Vec<CredentialSet>>,
    /// Dynamic credential sources per provider for runtime registry refreshes.
    pub dynamic_credential_sources: HashMap<String, DynamicCredentialSource>,
    /// Credential rotation state per provider.
    pub credential_state: HashMap<String, ProviderCredentialState>,
    /// Whether auto-switch on credential errors is enabled.
    pub auto_switch_enabled: bool,
    /// The rate/usage-limit wait-out policy (`RAR5`): the threshold $N$ and
    /// the agent's in-flight hold limit.
    pub rate_limit_wait: RateLimitWaitPolicy,
    /// The Agent Harbor session this proxy session serves: its bound account
    /// and repository LLM policy (`RAR5`). `None` for a proxy session prepared
    /// without one, whose switching is confined only by its
    /// [`DynamicCredentialSource`].
    pub account_binding: Option<SessionAccountBinding>,
}

impl SessionConfig {
    /// Whether the session's repository LLM policy lets `account_name` serve
    /// `provider_name`'s requests: the session binding's
    /// $\text{EffectiveAccounts}(S)$ and the provider's dynamic source must
    /// both permit it (`RAR-AREQ4`).
    pub fn permits_account(&self, provider_name: &str, account_name: &str) -> bool {
        self.account_binding
            .as_ref()
            .is_none_or(|binding| binding.permits(account_name))
            && self
                .dynamic_credential_sources
                .get(provider_name)
                .is_none_or(|source| source.permits_account(account_name))
    }

    /// The `preferred-accounts` tier of `account_name` (lower is preferred).
    fn preference_tier(&self, provider_name: &str, account_name: &str) -> usize {
        match &self.account_binding {
            Some(binding) if !binding.preferred_accounts.is_empty() => {
                binding.preference_tier(account_name)
            }
            _ => self
                .dynamic_credential_sources
                .get(provider_name)
                .map_or(0, |source| source.preference_tier(account_name)),
        }
    }

    /// The label of the account currently serving `provider_name`: the
    /// switched-to alternate, else the session's bound primary account.
    pub fn active_account_label(&self, provider_name: &str) -> String {
        self.credential_state
            .get(provider_name)
            .and_then(|state| state.active_account_name.clone())
            .or_else(|| self.primary_account_name(provider_name))
            .unwrap_or_else(|| "primary".to_string())
    }

    /// The name of the session's primary account, when the launcher named it.
    fn primary_account_name(&self, provider_name: &str) -> Option<String> {
        self.account_binding
            .as_ref()
            .and_then(|binding| binding.associated_account.clone())
            .or_else(|| {
                self.dynamic_credential_sources
                    .get(provider_name)
                    .map(|source| source.primary_account_name.clone())
            })
    }
}

/// How a credential switch treats the other credentials of the account that
/// is serving the provider now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SameAccount {
    /// Never switch to the same account (its usage limit is shared by all
    /// its credentials).
    Exclude,
    /// Try the same account's refreshed credential before any other account.
    TryFirst,
    /// Only the same account's refreshed (not yet failed) credential.
    Only,
}

/// A provider's credential and rotation state in one session, from before a
/// switch ([`SessionManager::switch_credential_reversibly`]).
#[derive(Debug, Clone)]
pub struct CredentialBeforeSwitch {
    /// The session the switch was made in.
    session_id: String,
    provider: ProviderConfig,
    state: ProviderCredentialState,
}

/// Session information stored per API key
#[derive(Debug, Clone)]
pub struct SessionInfo {
    pub session_id: String,
    pub api_key: String,
    /// The session's own configuration: its providers with their
    /// credentials, its account binding and its limit policy. Held once per
    /// preparation, shared with no other session.
    pub config: SessionConfig,
    /// When this session was last looked up: its own idle clock.
    pub last_used: Instant,
    /// When this session was prepared: its lifetime is counted from here.
    pub prepared_at: Instant,
}

tokio::task_local! {
    /// The key of the prepared session that admitted the request being
    /// served (the client gate sets it), so its routing fails closed when that
    /// session is gone, whatever the session manager still remembers.
    static ADMITTED_SESSION: String;
}

/// Run `future` as serving a request the prepared session `key` admitted
/// ([`admitted_session`]); with `None`, as serving no such request.
pub async fn with_admitted_session<F: std::future::Future>(
    key: Option<String>,
    future: F,
) -> F::Output {
    match key {
        Some(key) => ADMITTED_SESSION.scope(key, future).await,
        None => future.await,
    }
}

/// The key of the prepared session that admitted the request this task
/// serves, if one did ([`with_admitted_session`]). A handler that hands its
/// request to another task carries it there.
pub fn admitted_session() -> Option<String> {
    ADMITTED_SESSION.try_with(Clone::clone).ok()
}

/// The error of a request routed by a session that has ended or expired.
fn session_ended_error() -> Error {
    Error::Authentication {
        message: "the session this request names has ended or expired; prepare a new session"
            .to_string(),
    }
}

/// What the session manager knows of a key.
#[derive(Debug, Clone)]
pub enum SessionLookup {
    /// A live session, with its routing configuration.
    Live(Box<SessionConfig>),
    /// The key named a session that has ended or expired, or its preparation failed: a request it
    /// routes is refused, never served with the proxy's own configuration.
    Ended,
    /// The key never named a session (or its record has aged out).
    Unknown,
}

/// The most ended keys the session manager records. Past it, keys older
/// than the maximum lifetime go first, then the oldest, so the record stays
/// bounded however fast sessions are prepared and ended. A key given up this
/// way is no longer told apart from one that never named a session.
pub const MAX_ENDED_SESSION_KEYS: usize = 65_536;

/// Session manager for dynamic routing configurations
///
/// # Lock order
///
/// Every method that holds more than one of the locks below takes them in
/// this order, and releases one before taking an earlier one again:
/// `sessions`, then `ended`. A method may skip either; none takes them in
/// another order, so concurrent prepares, lookups, ends and sweeps cannot
/// deadlock.
#[derive(Debug)]
pub struct SessionManager {
    /// Map from API key to session info
    sessions: RwLock<HashMap<String, SessionInfo>>,
    /// The SHA-256 digests of keys whose session ended or expired, or whose
    /// preparation failed ([`Self::refuse_key`]), with when:
    /// a request such a key routes is refused. Kept for the maximum
    /// lifetime, longer than any request a live session admitted, and never
    /// more than [`MAX_ENDED_SESSION_KEYS`] of them.
    ended: RwLock<HashMap<String, Instant>>,
    /// How long a session may stay unused before it expires.
    session_timeout: Duration,
    /// The longest a session lives from when it was prepared.
    max_lifetime: Duration,
}

impl SessionManager {
    /// A manager whose sessions expire after the default idle timeout
    /// ([`crate::config::DEFAULT_SESSION_IDLE_TIMEOUT_SECONDS`]).
    pub fn new() -> Self {
        Self::with_idle_timeout(Duration::from_secs(
            crate::config::DEFAULT_SESSION_IDLE_TIMEOUT_SECONDS,
        ))
    }

    /// A manager whose sessions expire once unused for `idle_timeout`, and
    /// live at most the default maximum lifetime
    /// ([`crate::config::DEFAULT_SESSION_MAX_LIFETIME_SECONDS`]).
    pub fn with_idle_timeout(idle_timeout: Duration) -> Self {
        Self::with_limits(
            idle_timeout,
            Duration::from_secs(crate::config::DEFAULT_SESSION_MAX_LIFETIME_SECONDS),
        )
    }

    /// A manager whose sessions expire once unused for `idle_timeout`, or
    /// `max_lifetime` after they were prepared, whichever comes first.
    pub fn with_limits(idle_timeout: Duration, max_lifetime: Duration) -> Self {
        Self {
            sessions: RwLock::new(HashMap::new()),
            ended: RwLock::new(HashMap::new()),
            session_timeout: idle_timeout,
            max_lifetime,
        }
    }

    /// How long a session may stay unused before it expires.
    pub fn idle_timeout(&self) -> Duration {
        self.session_timeout
    }

    /// The longest a session lives from when it was prepared.
    pub fn max_lifetime(&self) -> Duration {
        self.max_lifetime
    }

    /// Whether `session` has expired: idle past the idle timeout, or older
    /// than the maximum lifetime.
    fn is_expired(&self, session: &SessionInfo) -> bool {
        session.last_used.elapsed() > self.session_timeout
            || session.prepared_at.elapsed() > self.max_lifetime
    }

    /// Record that the session `api_key` named has ended or expired, keeping
    /// the record within [`MAX_ENDED_SESSION_KEYS`]: past it, entries older
    /// than the maximum lifetime are dropped, then the oldest, down to seven
    /// eighths of the cap so a full record is not pruned on every end.
    fn record_ended(&self, ended: &mut HashMap<String, Instant>, api_key: &str) {
        ended.insert(crate::admin::sha256_hex(api_key), Instant::now());
        if ended.len() <= MAX_ENDED_SESSION_KEYS {
            return;
        }
        let max_lifetime = self.max_lifetime;
        ended.retain(|_, at| at.elapsed() <= max_lifetime);
        if ended.len() <= MAX_ENDED_SESSION_KEYS {
            return;
        }
        let keep = MAX_ENDED_SESSION_KEYS - MAX_ENDED_SESSION_KEYS / 8;
        let mut by_age = ended.iter().map(|(digest, at)| (*at, digest.clone())).collect::<Vec<_>>();
        by_age.sort_unstable_by_key(|(at, _)| *at);
        for (_, digest) in by_age.into_iter().take(ended.len() - keep) {
            ended.remove(&digest);
        }
    }

    /// Remove sessions unused for longer than the idle timeout every
    /// `every`, until the manager is dropped, so a session nobody looks up
    /// again does not stay held. Logs `llm_proxy_sessions_expired` for each
    /// sweep that removed any.
    pub fn spawn_reaper(self: &Arc<Self>, every: Duration) -> tokio::task::JoinHandle<()> {
        let manager = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(every).await;
                let Some(manager) = manager.upgrade() else {
                    return;
                };
                let expired = manager.cleanup_expired_sessions().await;
                if expired > 0 {
                    tracing::info!(
                        event = "llm_proxy_sessions_expired",
                        count = expired,
                        "removed prepared sessions unused for longer than their idle timeout"
                    );
                }
            }
        })
    }

    /// Prepare a session with custom routing configuration
    pub async fn prepare_session(
        &self,
        api_key: String,
        providers: Vec<ProviderDefinition>,
        model_mappings: Vec<ModelMapping>,
        default_provider: String,
    ) -> Result<String> {
        // Delegate to the extended version with empty alternate credentials
        let extended_providers: Vec<ExtendedProviderDefinition> = providers
            .into_iter()
            .map(|p| ExtendedProviderDefinition {
                provider: p,
                alternate_credentials: vec![],
                dynamic_credential_source: None,
            })
            .collect();
        self.prepare_session_extended(
            api_key,
            extended_providers,
            model_mappings,
            default_provider,
            false,
        )
        .await
    }

    /// Prepare a session with multiple credential sets per provider (M9 Strategy 3).
    ///
    /// This extended version accepts alternate credentials for each provider,
    /// allowing the proxy to switch credentials on 401/403/429 errors.
    ///
    /// # Arguments
    /// * `api_key` - Client API key for this session
    /// * `providers` - Provider definitions with optional alternate credentials
    /// * `model_mappings` - Model-to-provider routing rules
    /// * `default_provider` - Fallback provider name
    /// * `auto_switch_enabled` - Whether to automatically switch credentials on errors
    pub async fn prepare_session_extended(
        &self,
        api_key: String,
        providers: Vec<ExtendedProviderDefinition>,
        model_mappings: Vec<ModelMapping>,
        default_provider: String,
        auto_switch_enabled: bool,
    ) -> Result<String> {
        self.prepare_session_with_limits(
            api_key,
            providers,
            model_mappings,
            default_provider,
            auto_switch_enabled,
            (RateLimitWaitPolicy::default(), None),
        )
        .await
    }

    /// [`Self::prepare_session_extended`] with the session's wait-out policy
    /// and Agent Harbor session binding. The session exists with all of its
    /// configuration or, when the call is dropped before it returns, not at
    /// all.
    async fn prepare_session_with_limits(
        &self,
        api_key: String,
        providers: Vec<ExtendedProviderDefinition>,
        model_mappings: Vec<ModelMapping>,
        default_provider: String,
        auto_switch_enabled: bool,
        (rate_limit_wait, account_binding): (RateLimitWaitPolicy, Option<SessionAccountBinding>),
    ) -> Result<String> {
        let session_id = format!("session-{}", uuid::Uuid::new_v4());

        // Convert provider definitions to ProviderConfig and extract alternate credentials
        let mut session_providers = HashMap::new();
        let mut alternate_credentials: HashMap<String, Vec<CredentialSet>> = HashMap::new();
        let mut dynamic_credential_sources: HashMap<String, DynamicCredentialSource> =
            HashMap::new();
        let mut credential_state: HashMap<String, ProviderCredentialState> = HashMap::new();

        for ext_provider in providers {
            let provider_def = ext_provider.provider;
            let provider_api_key = provider_api_key_from_headers(
                &provider_def.name,
                provider_def.auth_mode,
                &provider_def.headers,
            );
            let provider_config = ProviderConfig {
                name: provider_def.name.clone(),
                base_url: provider_def.base_url,
                api_key: provider_api_key,
                headers: provider_def.headers,
                models: vec![], // Not needed for session routing
                weight: 1,
                rate_limit_rpm: None,
                timeout_seconds: None,
                auth_mode: provider_def.auth_mode,
                cloaking: provider_def.cloaking,
                browser_backend: provider_def.browser_backend,
            };

            // Store alternate credentials if any
            if !ext_provider.alternate_credentials.is_empty() {
                let mut creds = ext_provider.alternate_credentials;
                // Sort by priority (lower = higher priority)
                creds.sort_by_key(|c| c.priority);
                alternate_credentials.insert(provider_def.name.clone(), creds);
            }

            if let Some(source) = ext_provider.dynamic_credential_source {
                dynamic_credential_sources.insert(provider_def.name.clone(), source);
            }

            // Initialize credential state
            credential_state.insert(
                provider_def.name.clone(),
                ProviderCredentialState::default(),
            );

            session_providers.insert(provider_def.name, provider_config);
        }
        let auto_switch_enabled = auto_switch_enabled || !dynamic_credential_sources.is_empty();

        // Create session config
        let session_config = SessionConfig {
            providers: session_providers,
            model_mappings,
            default_provider,
            created_at: Instant::now(),
            last_used: Instant::now(),
            alternate_credentials,
            dynamic_credential_sources,
            credential_state,
            auto_switch_enabled,
            rate_limit_wait,
            account_binding,
        };

        // The manager's lock order: sessions, ended. Both are held before the
        // first change: nothing is awaited from there on.
        let mut sessions = self.sessions.write().await;
        let mut ended = self.ended.write().await;
        let now = Instant::now();
        // A key prepared again gets exactly the configuration given now.
        sessions.insert(
            api_key.clone(),
            SessionInfo {
                session_id: session_id.clone(),
                api_key: api_key.clone(),
                config: session_config,
                last_used: now,
                prepared_at: now,
            },
        );
        ended.remove(&crate::admin::sha256_hex(&api_key));

        Ok(session_id)
    }

    /// The routing configuration of the session `api_key` names, which
    /// counts as a use of it; `None` for an ended, expired or unknown key.
    pub async fn get_session_config(&self, api_key: &str) -> Option<SessionConfig> {
        match self.lookup(api_key).await {
            SessionLookup::Live(config) => Some(*config),
            SessionLookup::Ended | SessionLookup::Unknown => None,
        }
    }

    /// What `api_key` names, which counts as a use of a live session. A
    /// session idle past the idle timeout or older than the maximum lifetime
    /// has expired: it is removed here, and its key is [`SessionLookup::Ended`].
    pub async fn lookup(&self, api_key: &str) -> SessionLookup {
        // The manager's lock order: sessions, ended.
        let mut sessions = self.sessions.write().await;
        let Some(session_info) = sessions.get_mut(api_key) else {
            drop(sessions);
            let ended = self.ended.read().await;
            return if ended.contains_key(&crate::admin::sha256_hex(api_key)) {
                SessionLookup::Ended
            } else {
                SessionLookup::Unknown
            };
        };
        if self.is_expired(session_info) {
            sessions.remove(api_key);
            self.record_ended(&mut *self.ended.write().await, api_key);
            tracing::info!(
                event = "llm_proxy_sessions_expired",
                count = 1,
                "a prepared session idle past its idle timeout or older than its maximum \
                 lifetime expired"
            );
            return SessionLookup::Ended;
        }
        let now = Instant::now();
        session_info.last_used = now;
        session_info.config.last_used = now;
        SessionLookup::Live(Box::new(session_info.config.clone()))
    }

    pub async fn active_credential_account(
        &self,
        api_key: &str,
        provider_name: &str,
    ) -> Option<String> {
        let sessions = self.sessions.read().await;
        let config = &sessions.get(api_key)?.config;
        Some(
            config
                .credential_state
                .get(provider_name)
                .and_then(|state| state.active_account_name.clone())
                .unwrap_or_else(|| "primary".to_string()),
        )
    }

    /// Advance the active credential for a session provider.
    ///
    /// Only alternates the session's repository LLM policy permits are
    /// eligible ($\text{AllowedProviders}(S) \cap \text{AllowedAccounts}(S)$,
    /// [`SessionConfig::permits_account`]), ranked by `preferred-accounts`
    /// and then by their priority (`RAR-AREQ4`); an excluded alternate is
    /// skipped even when it was seeded at launch. The returned credential set
    /// has already been persisted as the current credential for subsequent
    /// requests in this session.
    pub async fn switch_to_next_credential(
        &self,
        api_key: &str,
        provider_name: &str,
    ) -> Option<(CredentialSet, u32)> {
        self.switch_to_next_permitted_credential(api_key, provider_name, SameAccount::TryFirst)
            .await
    }

    /// [`Self::switch_to_next_credential`] with an explicit treatment of the
    /// other credentials of the account currently serving the provider: the
    /// account's refreshed token is retried before any decision
    /// ([`SameAccount::Only`]); a usage limit is per account, so a rotation
    /// after a rate-limit fault never lands on the same account
    /// ([`SameAccount::Exclude`]); after an authentication failure the
    /// account's refreshed token is tried first ([`SameAccount::TryFirst`]).
    pub async fn switch_to_next_permitted_credential(
        &self,
        api_key: &str,
        provider_name: &str,
        same_account: SameAccount,
    ) -> Option<(CredentialSet, u32)> {
        let mut sessions = self.sessions.write().await;
        let config = &mut sessions.get_mut(api_key)?.config;
        Self::switch_credential_in(config, provider_name, same_account)
    }

    /// SDS7: [`Self::switch_to_next_permitted_credential`], with what
    /// [`Self::undo_credential_switch`] needs should the session row refuse
    /// the switch. Both are taken under one lock, so they are of one session.
    pub async fn switch_credential_reversibly(
        &self,
        api_key: &str,
        provider_name: &str,
        same_account: SameAccount,
    ) -> Option<(CredentialSet, u32, CredentialBeforeSwitch)> {
        let mut sessions = self.sessions.write().await;
        let session = sessions.get_mut(api_key)?;
        let before = CredentialBeforeSwitch {
            session_id: session.session_id.clone(),
            provider: session.config.providers.get(provider_name)?.clone(),
            state: session.config.credential_state.get(provider_name)?.clone(),
        };
        let (credential, switch_count) =
            Self::switch_credential_in(&mut session.config, provider_name, same_account)?;
        Some((credential, switch_count, before))
    }

    /// Switch `provider_name` to the best permitted credential of `config`.
    fn switch_credential_in(
        config: &mut SessionConfig,
        provider_name: &str,
        same_account: SameAccount,
    ) -> Option<(CredentialSet, u32)> {
        let active_headers = config.providers.get(provider_name)?.headers.clone();
        let active_label = config.active_account_label(provider_name);
        let failed_credential_ids = {
            let state = config.credential_state.get_mut(provider_name)?;
            let failed_account = state.active_account_name.as_deref().unwrap_or("primary");
            let failed_credential_id = credential_attempt_id(failed_account, &active_headers);
            state.failed_credential_ids.insert(failed_credential_id);
            // The same credential reloaded under the account's own label (the
            // primary's home credential) is the failed one too.
            state
                .failed_credential_ids
                .insert(credential_attempt_id(&active_label, &active_headers));
            if state.exhausted {
                return None;
            }
            state.failed_credential_ids.clone()
        };

        let next_credential = Self::next_permitted_alternate(
            config,
            provider_name,
            &failed_credential_ids,
            &active_label,
            same_account,
        );

        let state = config.credential_state.get_mut(provider_name)?;
        match next_credential {
            Some((index, credential)) => {
                state.current_index = index + 1;
                state.active_account_name = Some(credential.account_name.clone());
                state.switch_count += 1;
                state.exhausted = false;
                let switch_count = state.switch_count;

                if let Some(provider_config) = config.providers.get_mut(provider_name) {
                    provider_config.headers =
                        headers_with_credential(&provider_config.headers, &credential);
                    provider_config.api_key = provider_api_key_from_headers(
                        &provider_config.name,
                        provider_config.auth_mode,
                        &provider_config.headers,
                    );
                }

                Some((credential, switch_count))
            }
            None => {
                state.exhausted = true;
                None
            }
        }
    }

    /// The best permitted alternate that has not failed: the active
    /// account's own refreshed credential first when `same_account` says so
    /// (or never), then the lowest `preferred-accounts` tier, then list
    /// (priority) order.
    fn next_permitted_alternate(
        config: &SessionConfig,
        provider_name: &str,
        failed_credential_ids: &HashSet<String>,
        active_label: &str,
        same_account: SameAccount,
    ) -> Option<(usize, CredentialSet)> {
        let alternates = config.alternate_credentials.get(provider_name)?;
        alternates
            .iter()
            .enumerate()
            .filter(|(_, credential)| {
                !failed_credential_ids.contains(&credential_attempt_id(
                    &credential.account_name,
                    &credential.headers,
                ))
            })
            .filter(|(_, credential)| match same_account {
                SameAccount::Exclude => credential.account_name != active_label,
                SameAccount::Only => credential.account_name == active_label,
                SameAccount::TryFirst => true,
            })
            .filter(|(_, credential)| {
                let permitted = config.permits_account(provider_name, &credential.account_name);
                if !permitted {
                    info!(
                        provider = %provider_name,
                        account = %credential.account_name,
                        "Skipping credential alternate because the session's repository LLM policy does not permit it"
                    );
                }
                permitted
            })
            .min_by_key(|(index, credential)| {
                (
                    credential.account_name != active_label,
                    config.preference_tier(provider_name, &credential.account_name),
                    *index,
                )
            })
            .map(|(index, credential)| (index, credential.clone()))
    }

    /// Whether a permitted alternate account (other than the one serving the
    /// provider now) is available for the session, after the latest
    /// [`Self::refresh_dynamic_credentials_for_provider`]. This is the "a
    /// permitted alternate exists" input of the wait-out decision
    /// ([`decide_rate_limit_action`]).
    pub async fn has_permitted_alternate(&self, api_key: &str, provider_name: &str) -> bool {
        self.has_permitted_credential(api_key, provider_name, SameAccount::Exclude)
            .await
    }

    /// Whether a permitted, not yet failed credential matching `same_account`
    /// is available (without switching to it).
    pub async fn has_permitted_credential(
        &self,
        api_key: &str,
        provider_name: &str,
        same_account: SameAccount,
    ) -> bool {
        self.peek_permitted_credential(api_key, provider_name, same_account)
            .await
            .is_some()
    }

    /// The credential [`Self::switch_to_next_permitted_credential`] would
    /// switch to, without switching: the session's state is unchanged. A
    /// detour (decision Q95) sends one request with it.
    pub async fn peek_permitted_credential(
        &self,
        api_key: &str,
        provider_name: &str,
        same_account: SameAccount,
    ) -> Option<CredentialSet> {
        let sessions = self.sessions.read().await;
        let config = &sessions.get(api_key)?.config;
        let state = config.credential_state.get(provider_name)?;
        let active_label = config.active_account_label(provider_name);
        // The serving credential itself is no candidate.
        let mut failed = state.failed_credential_ids.clone();
        if let Some(provider) = config.providers.get(provider_name) {
            let serving = state.active_account_name.as_deref().unwrap_or("primary");
            failed.insert(credential_attempt_id(serving, &provider.headers));
            failed.insert(credential_attempt_id(&active_label, &provider.headers));
        }
        Self::next_permitted_alternate(config, provider_name, &failed, &active_label, same_account)
            .map(|(_, credential)| credential)
    }

    /// SDS7: add the session row's data-source governing set to the proxy
    /// session's binding, so the next switch decision only considers accounts
    /// every source the agent has read allows. The set only grows; a session
    /// without a binding is left alone (it is outside any Agent Harbor
    /// session, and so has no governing set).
    pub async fn refresh_governing_data_sources(
        &self,
        api_key: &str,
        governing: Vec<ah_domain_types::DataSourceGovernance>,
    ) {
        let mut sessions = self.sessions.write().await;
        let Some(binding) = sessions
            .get_mut(api_key)
            .and_then(|session| session.config.account_binding.as_mut())
        else {
            return;
        };
        for governance in governing {
            if !binding.governing_data_sources.contains(&governance) {
                binding.governing_data_sources.push(governance);
            }
        }
    }

    /// SDS7: undo a switch the session row refused, keeping the failure
    /// record of the refused credential so it is not chosen again, and mark
    /// the provider exhausted: the refusal means the session row admits no
    /// account this proxy session was about to use, so no further switch is
    /// tried. Only the session the switch was made in is changed: a key
    /// prepared again names another one, with a credential of its own.
    pub async fn undo_credential_switch(
        &self,
        api_key: &str,
        provider_name: &str,
        before: CredentialBeforeSwitch,
    ) {
        let CredentialBeforeSwitch {
            session_id,
            provider,
            mut state,
        } = before;
        let mut sessions = self.sessions.write().await;
        let Some(SessionInfo { config, .. }) =
            sessions.get_mut(api_key).filter(|session| session.session_id == session_id)
        else {
            return;
        };
        if let Some(current) = config.credential_state.get(provider_name) {
            state
                .failed_credential_ids
                .extend(current.failed_credential_ids.iter().cloned());
        }
        state.exhausted = true;
        config.providers.insert(provider_name.to_string(), provider);
        config.credential_state.insert(provider_name.to_string(), state);
    }

    /// Install the session's wait-out policy and Agent Harbor session binding
    /// (`RAR5`, from `/prepare-session`). Returns `false` for an unknown
    /// session.
    pub async fn configure_rate_limit_handling(
        &self,
        api_key: &str,
        policy: RateLimitWaitPolicy,
        binding: Option<SessionAccountBinding>,
    ) -> bool {
        let mut sessions = self.sessions.write().await;
        let Some(SessionInfo { config, .. }) = sessions.get_mut(api_key) else {
            return false;
        };
        config.rate_limit_wait = policy;
        config.account_binding = binding;
        true
    }

    /// The session's wait-out policy and binding.
    pub async fn rate_limit_handling(
        &self,
        api_key: &str,
    ) -> Option<(RateLimitWaitPolicy, Option<SessionAccountBinding>)> {
        let sessions = self.sessions.read().await;
        let config = &sessions.get(api_key)?.config;
        Some((config.rate_limit_wait, config.account_binding.clone()))
    }

    /// The label of the account serving `provider_name` for the session.
    pub async fn active_account_label(&self, api_key: &str, provider_name: &str) -> Option<String> {
        let sessions = self.sessions.read().await;
        let config = &sessions.get(api_key)?.config;
        Some(config.active_account_label(provider_name))
    }

    /// The account whose credential the session's next request to
    /// `provider_name` carries (`ProviderCredentialState::active_account_name`
    /// after a switch, else the session's bound primary account), or `None`
    /// when the launcher named no account. Unlike
    /// [`Self::active_account_label`] it never answers the `"primary"`
    /// placeholder, so a limit observation is never attributed to an account
    /// nobody named (Account Limits Dashboard AL2).
    pub async fn serving_account(&self, api_key: &str, provider_name: &str) -> Option<String> {
        let sessions = self.sessions.read().await;
        let config = &sessions.get(api_key)?.config;
        config
            .credential_state
            .get(provider_name)
            .and_then(|state| state.active_account_name.clone())
            .or_else(|| config.primary_account_name(provider_name))
    }

    /// Refresh dynamic credential alternates for a provider from the on-disk
    /// Agent Harbor credentials registry.
    pub async fn refresh_dynamic_credentials_for_provider(
        &self,
        api_key: &str,
        provider_name: &str,
    ) -> Result<Option<usize>> {
        let (session_id, source) = {
            let sessions = self.sessions.read().await;
            let Some(session) = sessions.get(api_key) else {
                return Ok(None);
            };
            let source = session.config.dynamic_credential_sources.get(provider_name);
            (session.session_id.clone(), source.cloned())
        };

        let Some(source) = source else {
            return Ok(None);
        };

        let mut refreshed_credentials = source.load_alternate_credentials().await?;
        refreshed_credentials.sort_by_key(|credential| credential.priority);
        Ok(self
            .install_reloaded_credentials(
                api_key,
                &session_id,
                provider_name,
                refreshed_credentials,
            )
            .await)
    }

    /// Give the session `session_id` its reloaded alternates; how many, or
    /// `None` when `api_key` names it no longer or `provider_name` has no
    /// dynamic source in it. Loading takes a while: a key prepared again
    /// meanwhile names another session, which these credentials are not for.
    async fn install_reloaded_credentials(
        &self,
        api_key: &str,
        session_id: &str,
        provider_name: &str,
        reloaded: Vec<CredentialSet>,
    ) -> Option<usize> {
        let count = reloaded.len();
        let mut sessions = self.sessions.write().await;
        let SessionInfo { config, .. } =
            sessions.get_mut(api_key).filter(|session| session.session_id == session_id)?;
        if !config.dynamic_credential_sources.contains_key(provider_name) {
            return None;
        }

        config.alternate_credentials.insert(provider_name.to_string(), reloaded);

        let has_unfailed_credential = match (
            config.credential_state.get(provider_name),
            config.alternate_credentials.get(provider_name),
        ) {
            (Some(state), Some(credentials)) => credentials.iter().any(|credential| {
                !state.failed_credential_ids.contains(&credential_attempt_id(
                    &credential.account_name,
                    &credential.headers,
                ))
            }),
            _ => false,
        };

        if let Some(state) = config.credential_state.get_mut(provider_name) {
            state.exhausted = !has_unfailed_credential;
            if let Some(credentials) = config.alternate_credentials.get(provider_name) {
                state.current_index = state.current_index.min(credentials.len());
            }
        }

        Some(count)
    }

    /// End a session explicitly
    pub async fn end_session(&self, api_key: &str) -> Result<()> {
        // The manager's lock order: sessions, ended.
        let mut sessions = self.sessions.write().await;
        if sessions.remove(api_key).is_some() {
            self.record_ended(&mut *self.ended.write().await, api_key);
        }
        Ok(())
    }

    /// Refuse `api_key` like the key of an ended session: end its session, if
    /// it has one, and record the key as [`SessionLookup::Ended`] either way.
    async fn refuse_key(&self, api_key: &str) {
        // The manager's lock order: sessions, ended.
        let mut sessions = self.sessions.write().await;
        let mut ended = self.ended.write().await;
        sessions.remove(api_key);
        self.record_ended(&mut ended, api_key);
    }

    /// How many sessions are prepared now (expired ones count until the
    /// next cleanup).
    pub async fn session_count(&self) -> usize {
        self.sessions.read().await.len()
    }

    /// Clean up expired sessions
    pub async fn cleanup_expired_sessions(&self) -> usize {
        let mut sessions = self.sessions.write().await;
        let mut expired_sessions = Vec::new();

        // Find expired sessions, each by its own clocks.
        for (api_key, session_info) in sessions.iter() {
            if self.is_expired(session_info) {
                expired_sessions.push(api_key.clone());
            }
        }

        // Remove expired sessions, recording their keys as ended; forget
        // ended keys older than any session could live.
        let expired_count = expired_sessions.len();
        let mut ended = self.ended.write().await;
        for api_key in expired_sessions {
            if sessions.remove(&api_key).is_some() {
                self.record_ended(&mut ended, &api_key);
            }
        }
        let max_lifetime = self.max_lifetime;
        ended.retain(|_, at| at.elapsed() <= max_lifetime);

        expired_count
    }
}

impl Default for SessionManager {
    fn default() -> Self {
        Self::new()
    }
}

fn normalize_responses_request_payload(mut payload: serde_json::Value) -> serde_json::Value {
    let Some(input) = payload.get_mut("input") else {
        return payload;
    };

    if let Some(text) = input.as_str() {
        *input = serde_json::json!([
            {
                "type": "message",
                "role": "user",
                "content": [
                    {
                        "type": "input_text",
                        "text": text
                    }
                ]
            }
        ]);
    }

    payload
}

fn normalize_anthropic_request_payload(mut payload: serde_json::Value) -> serde_json::Value {
    if let Some(object) = payload.as_object_mut() {
        object.remove("thinking");
    }

    if let Some(system) = payload.get_mut("system") {
        if system.is_array() {
            *system = serde_json::Value::String(join_anthropic_content_text(system));
        }
    }

    if let Some(messages) = payload.get_mut("messages").and_then(|messages| messages.as_array_mut())
    {
        for message in messages {
            if let Some(content) = message.get_mut("content") {
                if content.is_array() {
                    *content = serde_json::Value::String(join_anthropic_content_text(content));
                }
            }
        }
    }

    payload
}

fn join_anthropic_content_text(content: &serde_json::Value) -> String {
    match content {
        serde_json::Value::String(text) => text.clone(),
        serde_json::Value::Array(items) => items
            .iter()
            .filter_map(|item| {
                if item.get("type").and_then(|kind| kind.as_str()) == Some("text") {
                    item.get("text").and_then(|text| text.as_str()).map(str::to_string)
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn openai_responses_payload_to_sse(payload: &serde_json::Value) -> String {
    let response_id = payload.get("id").and_then(|id| id.as_str()).unwrap_or("resp_local_backend");

    let mut sse = String::new();
    push_sse_event(
        &mut sse,
        "response.created",
        serde_json::json!({
            "type": "response.created",
            "response": {
                "id": response_id
            }
        }),
    );

    if let Some(output_items) = payload.get("output").and_then(|output| output.as_array()) {
        for item in output_items {
            push_sse_event(
                &mut sse,
                "response.output_item.done",
                serde_json::json!({
                    "type": "response.output_item.done",
                    "item": item
                }),
            );
        }
    }

    push_sse_event(
        &mut sse,
        "response.completed",
        serde_json::json!({
            "type": "response.completed",
            "response": completed_response_payload(payload, response_id)
        }),
    );

    sse
}

fn completed_response_payload(payload: &serde_json::Value, response_id: &str) -> serde_json::Value {
    let mut response = serde_json::json!({
        "id": response_id
    });

    if let Some(usage) = payload.get("usage") {
        let input_tokens = usage.get("input_tokens").and_then(|value| value.as_i64()).unwrap_or(0);
        let output_tokens =
            usage.get("output_tokens").and_then(|value| value.as_i64()).unwrap_or(0);
        response["usage"] = serde_json::json!({
            "input_tokens": input_tokens,
            "output_tokens": output_tokens,
            "total_tokens": input_tokens + output_tokens
        });
    }

    response
}

fn push_sse_event(sse: &mut String, event: &str, payload: serde_json::Value) {
    sse.push_str("event: ");
    sse.push_str(event);
    sse.push_str("\ndata: ");
    sse.push_str(&payload.to_string());
    sse.push_str("\n\n");
}

fn anthropic_payload_to_sse(payload: &serde_json::Value) -> String {
    let message_id = payload.get("id").and_then(|id| id.as_str()).unwrap_or("msg_local_backend");
    let model = payload.get("model").and_then(|model| model.as_str()).unwrap_or("local-backend");
    let input_tokens = payload
        .get("usage")
        .and_then(|usage| usage.get("input_tokens"))
        .and_then(|value| value.as_i64())
        .unwrap_or(0);
    let output_tokens = payload
        .get("usage")
        .and_then(|usage| usage.get("output_tokens"))
        .and_then(|value| value.as_i64())
        .unwrap_or(0);
    let stop_reason = payload
        .get("stop_reason")
        .and_then(|value| value.as_str())
        .unwrap_or("end_turn");

    let mut sse = String::new();
    push_sse_event(
        &mut sse,
        "message_start",
        serde_json::json!({
            "type": "message_start",
            "message": {
                "id": message_id,
                "type": "message",
                "role": "assistant",
                "content": [],
                "model": model,
                "stop_reason": null,
                "stop_sequence": null,
                "usage": {
                    "input_tokens": input_tokens,
                    "output_tokens": 0
                }
            }
        }),
    );

    if let Some(blocks) = payload.get("content").and_then(|content| content.as_array()) {
        for (index, block) in blocks.iter().enumerate() {
            match block.get("type").and_then(|kind| kind.as_str()) {
                Some("text") => {
                    push_sse_event(
                        &mut sse,
                        "content_block_start",
                        serde_json::json!({
                            "type": "content_block_start",
                            "index": index,
                            "content_block": {
                                "type": "text",
                                "text": ""
                            }
                        }),
                    );

                    if let Some(text) = block.get("text").and_then(|text| text.as_str()) {
                        if !text.is_empty() {
                            push_sse_event(
                                &mut sse,
                                "content_block_delta",
                                serde_json::json!({
                                    "type": "content_block_delta",
                                    "index": index,
                                    "delta": {
                                        "type": "text_delta",
                                        "text": text
                                    }
                                }),
                            );
                        }
                    }

                    push_sse_event(
                        &mut sse,
                        "content_block_stop",
                        serde_json::json!({
                            "type": "content_block_stop",
                            "index": index
                        }),
                    );
                }
                Some("tool_use") => {
                    push_sse_event(
                        &mut sse,
                        "content_block_start",
                        serde_json::json!({
                            "type": "content_block_start",
                            "index": index,
                            "content_block": block
                        }),
                    );
                    push_sse_event(
                        &mut sse,
                        "content_block_stop",
                        serde_json::json!({
                            "type": "content_block_stop",
                            "index": index
                        }),
                    );
                }
                _ => {}
            }
        }
    }

    push_sse_event(
        &mut sse,
        "message_delta",
        serde_json::json!({
            "type": "message_delta",
            "delta": {
                "stop_reason": stop_reason,
                "stop_sequence": null
            },
            "usage": {
                "output_tokens": output_tokens
            }
        }),
    );
    push_sse_event(
        &mut sse,
        "message_stop",
        serde_json::json!({
            "type": "message_stop"
        }),
    );

    sse
}

/// The answer to the agent's request when the automated credential switcher
/// parked the session until its account's limit resets (`RAR5`): an HTTP 429
/// in the client's own error format with `Retry-After`, so the agent ends its
/// turn on an ordinary rate-limit error. Agent Harbor resumes the session on
/// the same account at the reset.
fn session_parked_response(
    client_format: ApiFormat,
    account: &str,
    reset_at_ms: u64,
    wait: Duration,
) -> ProxyResponse {
    let reset_at = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(
        i64::try_from(reset_at_ms).unwrap_or(i64::MAX),
    )
    .map(|at| at.to_rfc3339())
    .unwrap_or_else(|| reset_at_ms.to_string());
    let message = format!(
        "Agent Harbor paused this session: account {account} reached its usage limit, which \
         resets at {reset_at}. The session resumes automatically on the same account then."
    );
    let payload = match client_format {
        ApiFormat::Anthropic => serde_json::json!({
            "type": "error",
            "error": { "type": "rate_limit_error", "message": message },
        }),
        ApiFormat::OpenAI | ApiFormat::OpenAIResponses => serde_json::json!({
            "error": {
                "type": "rate_limit_exceeded",
                "code": "rate_limit_exceeded",
                "message": message,
            },
        }),
    };
    let retry_after_secs = wait.as_secs() + u64::from(wait.subsec_nanos() > 0);
    ProxyResponse::with_defaults(
        429,
        payload,
        HashMap::from([
            ("content-type".to_string(), "application/json".to_string()),
            ("retry-after".to_string(), retry_after_secs.to_string()),
        ]),
        None,
    )
}

/// Account health of the local proxy's credential switcher (decision Q95,
/// `specs/Remote-LLM-Proxy-Account-Selection.md` § Account health, § Local
/// mode): the same state machine as the remote proxy's
/// ([`ah_credentials::account_health::AccountHealthBook`]), so a single
/// provider `401` never moves a session here either. Shared by every session
/// of the process, keyed `<provider>:<account>` (the local switcher knows an
/// account by its provider and name, not always by its agent). Kept in
/// memory: the local proxy writes no health file.
#[derive(Debug, Default)]
struct LocalAccountHealth {
    book: std::sync::Mutex<ah_credentials::account_health::AccountHealthBook>,
    /// Added to the health clock: moved by tests only, so the rules are
    /// exercised without waiting minutes.
    clock_offset_ms: std::sync::atomic::AtomicI64,
}

impl LocalAccountHealth {
    fn key(provider: &str, account: &str) -> String {
        format!("{provider}:{account}")
    }

    fn now_ms(&self) -> i64 {
        ah_credentials::account_health::health_now_ms()
            .saturating_add(self.clock_offset_ms.load(Ordering::Relaxed))
    }

    fn book(&self) -> std::sync::MutexGuard<'_, ah_credentials::account_health::AccountHealthBook> {
        self.book.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// A provider `401` to `account` of `provider`, whose body was `body`
    /// (only its error code is kept).
    fn record_auth_failure(
        &self,
        provider: &str,
        account: &str,
        body: &str,
    ) -> ah_credentials::account_health::HealthTransition {
        use ah_credentials::account_health::{
            HealthSettings, HealthTransition, auth_failure_class,
        };
        let key = Self::key(provider, account);
        let class = auth_failure_class(body.as_bytes());
        let transition = self.book().record_auth_failure(
            &key,
            &class,
            self.now_ms(),
            &HealthSettings::default(),
        );
        match transition {
            HealthTransition::BecameSuspect => info!(
                account = %key,
                class = %class,
                "upstream answered 401; the account is suspect (not marked unhealthy unless 401s \
                 persist)"
            ),
            HealthTransition::BecameUnhealthy => warn!(
                account = %key,
                class = %class,
                "401s persisted past the window; the account is unhealthy and sessions move off it"
            ),
            _ => {}
        }
        transition
    }

    /// A successful answer with `account`'s credential: it is healthy again.
    fn record_success(&self, provider: &str, account: &str) {
        let key = Self::key(provider, account);
        let now_ms = self.now_ms();
        if self.book().record_success(&key, now_ms).changed_record() {
            info!(account = %key, "the account answered successfully; healthy again");
        }
    }

    fn is_unhealthy(&self, provider: &str, account: &str) -> bool {
        self.book().is_unhealthy(&Self::key(provider, account))
    }
}

/// What [`LlmApiProxy::prepare_configured_session`] configures besides the
/// providers: the `/prepare-session` `rate_limit_wait_out` and
/// `session_account_binding` objects.
#[derive(Debug, Clone, Default)]
pub struct SessionLimits {
    pub settings: RateLimitWaitSettings,
    pub binding: Option<SessionAccountBinding>,
}

/// A session's limits, ready to install: installing them can't fail.
struct OpenedSessionLimits {
    policy: RateLimitWaitPolicy,
    binding: Option<SessionAccountBinding>,
    ledger: Option<SessionAccountLedger>,
    recorder: Option<AccountLimitRecorder>,
    windows: Option<AccountLimitWindows>,
}

impl OpenedSessionLimits {
    async fn open(
        settings: &RateLimitWaitSettings,
        binding: Option<SessionAccountBinding>,
    ) -> anyhow::Result<Self> {
        let ledger = match &binding {
            Some(binding) => SessionAccountLedger::open(binding).await?,
            None => None,
        };
        let recorder = AccountLimitRecorder::for_session(binding.as_ref(), settings.agent);
        // AL26: the recorder of a prepared session reports breakage over the
        // daemon's outbox route when the launcher handed the coordinates,
        // which it does only while the consent gate is on (AL22's capture
        // wrapper rule; this process runs outside every sandbox). The
        // reporter stops when the launch's token is revoked, and its poster
        // ends with the recorder.
        let recorder = recorder.map(|recorder| {
            match binding
                .as_ref()
                .and_then(|binding| binding.breakage_outbox.as_ref())
                .and_then(crate::breakage_outbox::BreakageOutboxCoordinates::reporter)
            {
                Some(reporter) => recorder.with_breakage(reporter),
                None => recorder,
            }
        });
        let windows = AccountLimitWindows::for_session(binding.as_ref(), settings.agent);
        Ok(Self {
            policy: settings.policy(),
            binding,
            ledger,
            recorder,
            windows,
        })
    }
}

/// Set (or, with `None`, remove) what `map` holds for the session `api_key`.
fn set_for_session<T>(map: &mut HashMap<String, Arc<T>>, api_key: &str, value: Option<T>) {
    match value {
        Some(value) => {
            map.insert(api_key.to_string(), Arc::new(value));
        }
        None => {
            map.remove(api_key);
        }
    }
}

/// Main LLM API proxy struct
pub struct LlmApiProxy {
    config: Arc<RwLock<ProxyConfig>>,
    router: Arc<DynamicRouter>,
    metrics: Arc<MetricsCollector>,
    scenario_player: Option<Arc<RwLock<ScenarioPlayer>>>,
    session_manager: Arc<SessionManager>,
    http_client: reqwest::Client,
    browser_backend_pool: Arc<BrowserBackendPool>,
    /// Optional local backend router (health checks + session affinity).
    backend_router: Option<Arc<crate::backends::BackendRouter>>,
    /// Agent Notification Channel M9: each prepared session's first-response
    /// `ah agent notifications` bootstrap, keyed by the session's API key. Kept
    /// apart from [`SessionConfig`], which lookups clone: the bootstrap's
    /// at-most-once latch is one per session.
    monitor_bootstraps:
        Arc<RwLock<HashMap<String, Arc<crate::monitor_bootstrap::MonitorBootstrap>>>>,
    /// `RAR5`: each prepared session's durable account ledger (its row in the
    /// daemon database and its event log), keyed by the session's API key.
    session_ledgers: Arc<RwLock<HashMap<String, Arc<SessionAccountLedger>>>>,
    /// Account Limits Dashboard AL2: each prepared session's passive recorder of
    /// provider limit headers, keyed by the session's API key. Present only when
    /// the session binding names the daemon database, this device and the agent
    /// ([`AccountLimitRecorder::for_session`]).
    limit_recorders: Arc<RwLock<HashMap<String, Arc<AccountLimitRecorder>>>>,
    /// Account Limits Dashboard AL9: each prepared session's reader of the
    /// account limits store, the wait-out's cached reset fallback, keyed by
    /// the session's API key. Present whenever the session binding names the
    /// daemon database and the agent ([`AccountLimitWindows::for_session`]),
    /// with or without a recorder.
    limit_windows: Arc<RwLock<HashMap<String, Arc<AccountLimitWindows>>>>,
    /// Agent Notification Channel M5: each prepared `proxy-inject` session's
    /// response notes, keyed by the session's API key (kept apart from
    /// [`SessionConfig`] for the same reason as the bootstraps: the reader
    /// cursor and the ledger belong to one session).
    note_injectors: Arc<RwLock<HashMap<String, Arc<crate::notification_injection::NoteInjector>>>>,
    /// Provider overload absorption for OpenAI Responses traffic
    /// ([`crate::overload`]), fixed at construction from [`ProxyConfig::overload`].
    overload_policy: crate::overload::OverloadPolicy,
    /// The held overload sequences of the sessions this proxy serves
    /// (`crate::overload_sequence`), which the transport handlers report
    /// each Responses answer to.
    overload_sequences: crate::overload_sequence::OverloadHoldSequences,
    /// Decision Q95: when provider `401`s move a session to another account.
    account_health: Arc<LocalAccountHealth>,
    /// What observes every exchange this proxy serves: the session's full
    /// LLM traffic capture for its AHR file (HD-AREQ5, installed when
    /// `--record-llm-traffic-in-ahr` resolved for a trusted session) and the
    /// session-silence watch (HD-AREQ2, installed when
    /// `--proxy-silence-threshold` was given, which the launcher does by
    /// default since HD-AREQ8). Two independent settings
    /// ([`Self::set_exchange_monitors`]).
    monitors: crate::traffic_capture::ExchangeMonitors,
    /// OpenTelemetry export of this proxy's LLM spans, when configured
    /// ([`Self::set_telemetry`]).
    telemetry: Option<Arc<crate::otel::ProxyTelemetry>>,
    /// Spend circuit-breaker: each prepared session's turn gate, keyed by the
    /// session's API key (`specs/Spend-Circuit-Breakers.md` §"Boundary 1").
    /// Installed by [`Self::install_session_spend_gate`]; a session without one
    /// is not gated.
    spend_gates: Arc<RwLock<HashMap<String, Arc<ah_spend_gate::SpendGate>>>>,
}

impl LlmApiProxy {
    /// Create a new proxy instance
    pub async fn new(config: ProxyConfig) -> Result<Self> {
        // Validate configuration
        config.validate()?;

        let config = Arc::new(RwLock::new(config));
        let router = Arc::new(DynamicRouter::new(config.clone()).await?);
        let metrics = Arc::new(MetricsCollector::new().await?);
        let session_manager = {
            let server = &config.read().await.server;
            // A configuration file is bounded like the command line.
            let limit = |seconds: u64| {
                Duration::from_secs(seconds.min(crate::config::MAX_SESSION_LIMIT_SECONDS))
            };
            Arc::new(SessionManager::with_limits(
                limit(server.session_idle_timeout_seconds),
                limit(server.session_max_lifetime_seconds),
            ))
        };

        let scenario_player = if config.read().await.scenario.enabled {
            Some(Arc::new(RwLock::new(
                ScenarioPlayer::new(config.clone()).await?,
            )))
        } else {
            None
        };

        let http_client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(300))
            .build()?;

        // Initialize local backend router if configured.
        let backend_router = {
            let cfg = config.read().await;
            cfg.backends.as_ref().and_then(|bc| {
                if bc.backends.is_empty() {
                    debug!("Local backend routing disabled: backend list is empty");
                    None
                } else {
                    info!(
                        backend_count = bc.backends.len(),
                        session_affinity = bc.session_affinity,
                        "Initializing local backend router"
                    );
                    for backend in &bc.backends {
                        info!(
                            backend = %backend.name,
                            url = %backend.url,
                            health_endpoint = ?backend.health_endpoint,
                            "Configured local inference backend"
                        );
                    }
                    Some(Arc::new(crate::backends::BackendRouter::new(bc)))
                }
            })
        };

        let browser_backend_pool = Arc::new(BrowserBackendPool::new());
        let overload_policy = config.read().await.overload;

        Ok(Self {
            config,
            router,
            metrics,
            scenario_player,
            session_manager,
            http_client,
            browser_backend_pool,
            backend_router,
            monitor_bootstraps: Arc::new(RwLock::new(HashMap::new())),
            session_ledgers: Arc::new(RwLock::new(HashMap::new())),
            limit_recorders: Arc::new(RwLock::new(HashMap::new())),
            limit_windows: Arc::new(RwLock::new(HashMap::new())),
            note_injectors: Arc::new(RwLock::new(HashMap::new())),
            spend_gates: Arc::new(RwLock::new(HashMap::new())),
            overload_policy,
            overload_sequences: crate::overload_sequence::OverloadHoldSequences::default(),
            account_health: Arc::default(),
            monitors: crate::traffic_capture::ExchangeMonitors::default(),
            telemetry: None,
        })
    }

    /// Export an LLM generation span for every request this proxy serves
    /// (`specs/OpenTelemetry-Observability-Export.md`).
    pub fn set_telemetry(&mut self, telemetry: Arc<crate::otel::ProxyTelemetry>) {
        self.telemetry = Some(telemetry);
    }

    /// Observe every exchange this proxy serves with `monitors`: the AHR
    /// traffic capture (HD-AREQ5, `specs/Halt-Discovery.md` § "LLM traffic
    /// capture in AHR") and the session-silence watch (HD-AREQ2, § "Session
    /// silence detection").
    pub fn set_exchange_monitors(&mut self, monitors: crate::traffic_capture::ExchangeMonitors) {
        self.monitors = monitors;
    }

    /// What observes this proxy's exchanges.
    pub fn exchange_monitors(&self) -> &crate::traffic_capture::ExchangeMonitors {
        &self.monitors
    }

    /// The held overload sequences of the sessions this proxy serves
    /// (`crate::overload_sequence`).
    pub fn overload_sequences(&self) -> &crate::overload_sequence::OverloadHoldSequences {
        &self.overload_sequences
    }

    /// Check if scenario mode is enabled
    pub fn is_scenario_mode(&self) -> bool {
        self.scenario_player.is_some()
    }

    /// Return the first loaded scenario's initial prompt, when scenario mode is active.
    pub async fn first_scenario_initial_prompt(&self) -> Option<String> {
        let player = self.scenario_player.as_ref()?;
        let player = player.read().await;
        player
            .scenarios
            .first()
            .and_then(|record| record.scenario.effective_initial_prompt())
    }

    /// The model catalog the first loaded scenario declares (`acp.models`), as
    /// `(model id, display name)` pairs in declaration order; empty when it
    /// declares none or scenario mode is off. The Muse catalog route serves it.
    pub async fn first_scenario_models(&self) -> Vec<(String, Option<String>)> {
        let Some(player) = self.scenario_player.as_ref() else {
            return Vec::new();
        };
        let player = player.read().await;
        player
            .scenarios
            .first()
            .and_then(|record| record.scenario.acp.as_ref())
            .and_then(|acp| acp.models.as_ref())
            .map(|models| {
                models
                    .iter()
                    .map(|model| (model.model_id.clone(), model.name.clone()))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Prepare a session with custom routing configuration
    pub async fn prepare_session(
        &self,
        api_key: String,
        providers: Vec<ProviderDefinition>,
        model_mappings: Vec<ModelMapping>,
        default_provider: String,
    ) -> Result<String> {
        self.session_manager
            .prepare_session(api_key, providers, model_mappings, default_provider)
            .await
    }

    /// Prepare a session with multiple credential sets per provider (M9 Strategy 3).
    ///
    /// This extended version accepts alternate credentials for each provider,
    /// allowing the proxy to switch credentials on 401/403/429 errors.
    pub async fn prepare_session_extended(
        &self,
        api_key: String,
        providers: Vec<ExtendedProviderDefinition>,
        model_mappings: Vec<ModelMapping>,
        default_provider: String,
        auto_switch_enabled: bool,
    ) -> Result<String> {
        self.session_manager
            .prepare_session_extended(
                api_key,
                providers,
                model_mappings,
                default_provider,
                auto_switch_enabled,
            )
            .await
    }

    /// Prepare a session together with its limits
    /// ([`Self::prepare_session_extended`] and
    /// [`Self::configure_session_rate_limits`]) as one step: its credentials,
    /// account binding, limit policy and account ledger take effect at once,
    /// or, when the call is dropped before it returns, not at all. When the
    /// limits can't be opened, requests with `api_key` are refused like those
    /// of an ended session.
    pub async fn prepare_configured_session(
        &self,
        api_key: String,
        providers: Vec<ExtendedProviderDefinition>,
        model_mappings: Vec<ModelMapping>,
        default_provider: String,
        auto_switch_enabled: bool,
        limits: SessionLimits,
    ) -> anyhow::Result<String> {
        let opened = match OpenedSessionLimits::open(&limits.settings, limits.binding).await {
            Ok(opened) => opened,
            Err(error) => {
                self.session_manager.refuse_key(&api_key).await;
                if let Err(end_error) = self.end_session(&api_key).await {
                    warn!("Ending a session without configured limits: {end_error:#}");
                }
                return Err(error);
            }
        };
        // Every lock is held before the first change, these before the
        // session manager's, and nothing is awaited after it. No other method
        // holds one of these while it waits for another lock.
        let mut ledgers = self.session_ledgers.write().await;
        let mut recorders = self.limit_recorders.write().await;
        let mut windows = self.limit_windows.write().await;
        let session_id = self
            .session_manager
            .prepare_session_with_limits(
                api_key.clone(),
                providers,
                model_mappings,
                default_provider,
                auto_switch_enabled,
                (opened.policy, opened.binding),
            )
            .await?;
        set_for_session(&mut ledgers, &api_key, opened.ledger);
        set_for_session(&mut recorders, &api_key, opened.recorder);
        set_for_session(&mut windows, &api_key, opened.windows);
        Ok(session_id)
    }

    /// End a session explicitly
    pub async fn end_session(&self, api_key: &str) -> Result<()> {
        self.monitor_bootstraps.write().await.remove(api_key);
        self.session_ledgers.write().await.remove(api_key);
        self.limit_recorders.write().await.remove(api_key);
        self.limit_windows.write().await.remove(api_key);
        self.note_injectors.write().await.remove(api_key);
        self.spend_gates.write().await.remove(api_key);
        self.session_manager.end_session(api_key).await
    }

    /// Install a prepared session's rate/usage-limit wait-out policy and its
    /// Agent Harbor session binding (`RAR5`, the `/prepare-session`
    /// `rate_limit_wait_out` and `session_account_binding` objects), opening
    /// the session's durable account ledger when the binding names the
    /// session and its database.
    ///
    /// A binding whose database cannot be opened is an error: a session whose
    /// account switches could not be persisted would silently drift from its
    /// durable `associated_account`.
    ///
    /// It also installs the session's passive limit-header recorder
    /// (Account Limits Dashboard AL2), which opens that database lazily and
    /// never fails the session: a recorder that cannot write only logs.
    pub async fn configure_session_rate_limits(
        &self,
        api_key: &str,
        settings: &RateLimitWaitSettings,
        binding: Option<SessionAccountBinding>,
    ) -> anyhow::Result<()> {
        let opened = OpenedSessionLimits::open(settings, binding).await?;
        self.install_session_rate_limits(api_key, opened.policy, opened.binding, opened.ledger)
            .await?;
        self.install_account_limit_recorder(api_key, opened.recorder).await;
        set_for_session(
            &mut *self.limit_windows.write().await,
            api_key,
            opened.windows,
        );
        Ok(())
    }

    /// Install (or, with `None`, remove) the passive limit-header recorder of
    /// the session whose API key is `api_key` (Account Limits Dashboard AL2).
    /// Install (or, with `None`, remove) the spend gate of the session whose
    /// API key is `api_key` (spec §"Boundary 1").
    pub async fn install_session_spend_gate(
        &self,
        api_key: &str,
        gate: Option<ah_spend_gate::SpendGate>,
    ) {
        let mut gates = self.spend_gates.write().await;
        match gate {
            Some(gate) => {
                gates.insert(api_key.to_string(), Arc::new(gate));
            }
            None => {
                gates.remove(api_key);
            }
        }
    }

    /// The spend gate of the session `request` belongs to, if one is installed.
    async fn session_spend_gate(
        &self,
        request: &ProxyRequest,
    ) -> Option<Arc<ah_spend_gate::SpendGate>> {
        let api_key = self.extract_api_key_from_request(request).ok().flatten()?;
        self.spend_gates.read().await.get(&api_key).cloned()
    }

    pub async fn install_account_limit_recorder(
        &self,
        api_key: &str,
        recorder: Option<AccountLimitRecorder>,
    ) {
        set_for_session(&mut *self.limit_recorders.write().await, api_key, recorder);
    }

    /// [`Self::configure_session_rate_limits`] with an explicit policy and an
    /// already opened ledger.
    pub async fn install_session_rate_limits(
        &self,
        api_key: &str,
        policy: RateLimitWaitPolicy,
        binding: Option<SessionAccountBinding>,
        ledger: Option<SessionAccountLedger>,
    ) -> anyhow::Result<()> {
        if !self
            .session_manager
            .configure_rate_limit_handling(api_key, policy, binding)
            .await
        {
            anyhow::bail!("no prepared proxy session for this API key");
        }
        set_for_session(&mut *self.session_ledgers.write().await, api_key, ledger);
        Ok(())
    }

    /// Bootstrap `ah agent notifications` on the first qualifying request of the
    /// session whose API key is `api_key` (Agent Notification Channel M9,
    /// [`crate::monitor_bootstrap`]). The spec's ledger must be writable by
    /// this proxy; a bootstrap that cannot be audited is refused. The spec
    /// arrives over the network, so its ledger path is confined
    /// ([`crate::monitor_bootstrap::check_requested_ledger_path`]) before the
    /// proxy creates anything there.
    pub async fn register_monitor_bootstrap(
        &self,
        api_key: String,
        spec: ah_domain_types::monitor_bootstrap::MonitorBootstrapSpec,
    ) -> anyhow::Result<()> {
        if let Some(ledger) = spec.ledger.as_deref() {
            crate::monitor_bootstrap::check_requested_ledger_path(ledger)?;
        }
        // The presence lookup runs in the organization the spec names, which
        // the launcher took from the organization it authenticated: this one
        // proxy serves sessions of many organizations, so its own environment
        // names none of them. `/prepare-session` is unauthenticated, so a
        // caller can name any organization here — but the bootstrap only ever
        // answers requests carrying the API key registered with it, and the
        // lookup is read-only (`monitor_bootstrap::MonitorBootstrap`), so
        // naming another organization changes nothing but whether the caller's
        // own session is bootstrapped.
        let bootstrap = crate::monitor_bootstrap::MonitorBootstrap::new(spec)?;
        self.monitor_bootstraps.write().await.insert(api_key, Arc::new(bootstrap));
        Ok(())
    }

    /// Add the session's queued events, as Agent Harbor notes, to the
    /// responses of the session whose API key is `api_key` (Agent
    /// Notification Channel M5, the `proxy-inject` tier;
    /// [`crate::notification_injection`]). The spec's ledger must be writable
    /// by this proxy; notes that cannot be audited are refused. The spec
    /// arrives over the network, so its ledger path is confined
    /// ([`crate::monitor_bootstrap::check_requested_ledger_path`]) before the
    /// proxy creates anything there.
    pub async fn register_note_injector(
        &self,
        api_key: String,
        spec: ah_domain_types::proxy_note::ProxyNoteSpec,
    ) -> anyhow::Result<()> {
        let Some(ledger) = spec.ledger.as_deref() else {
            anyhow::bail!("the proxy note spec names no audit ledger");
        };
        crate::monitor_bootstrap::check_requested_ledger_path(ledger)?;
        let injector = crate::notification_injection::NoteInjector::new(spec)?;
        self.note_injectors.write().await.insert(api_key, Arc::new(injector));
        Ok(())
    }

    /// The note stage of [`Self::proxy_request`] on the request side: for a
    /// session with notes, fold the notes its ledger records out of the
    /// history and decide whether this request's response may carry one. A
    /// session registered without a note spec has no ledger here, so nothing
    /// is folded: note-shaped text this proxy cannot confirm stays the
    /// model's own (`notification_injection::prepare_request`).
    async fn note_request_stage(
        &self,
        request: &mut ProxyRequest,
    ) -> Option<(
        Arc<crate::notification_injection::NoteInjector>,
        crate::notification_injection::NoteWire,
    )> {
        use crate::notification_injection::{NoteEndpoint, NoteWire, prepare_request};
        let wire = match request.client_format {
            ApiFormat::Anthropic => NoteWire::AnthropicMessages,
            ApiFormat::OpenAI => NoteWire::OpenAiChatCompletions,
            ApiFormat::OpenAIResponses => NoteWire::OpenAiResponses,
        };
        let injector = match Self::extract_api_key_from_headers(&request.headers) {
            Some(api_key) => self.note_injectors.read().await.get(&api_key).cloned(),
            None => None,
        };
        let decided = prepare_request(
            injector.as_deref(),
            None,
            NoteEndpoint::Inference(wire),
            &mut request.payload,
        );
        Some((injector?, decided.armed?))
    }

    /// The note stage on the response side: the session's queued events
    /// added to `response` as an Agent Harbor note at its structured-item
    /// boundary, the provider's own response kept beside it
    /// ([`ProxyResponse::provider_original`]) for every consumer that reports
    /// provider output.
    async fn note_response_stage(
        injector: Arc<crate::notification_injection::NoteInjector>,
        wire: crate::notification_injection::NoteWire,
        mut response: ProxyResponse,
    ) -> ProxyResponse {
        use crate::notification_injection::note_complete_body_checked;
        if !(200..300).contains(&response.status) {
            return response;
        }
        // The noted body becomes a `String` (SSE) or a parsed payload (JSON)
        // here, so it is checked to be one **before** the note's events are
        // claimed and recorded (`note_complete_body_checked`): a body that
        // failed afterwards would have consumed events nobody was given.
        if let Some(sse) = response.sse_data.as_deref() {
            let noted_text = std::sync::Mutex::new(None);
            let accept = |noted: &[u8]| match std::str::from_utf8(noted) {
                Ok(text) => {
                    if let Ok(mut slot) = noted_text.lock() {
                        *slot = Some(text.to_string());
                    }
                    true
                }
                Err(error) => {
                    tracing::error!(
                        component = "llm-api-proxy",
                        operation = "proxy_note",
                        "a noted event stream would not be UTF-8; delivering the provider's: \
                         {error}"
                    );
                    false
                }
            };
            let Some(noted) =
                note_complete_body_checked(injector, wire, true, sse.as_bytes(), &accept).await
            else {
                return response;
            };
            let Some(noted) =
                noted_text.into_inner().ok().flatten().or_else(|| String::from_utf8(noted).ok())
            else {
                return response;
            };
            let original = response.sse_data.replace(noted);
            response.provider_original = Some(Box::new(ProviderOriginalResponse {
                payload: response.payload.clone(),
                sse_data: original,
            }));
            return response;
        }
        let Ok(body) = serde_json::to_vec(&response.payload) else {
            return response;
        };
        let noted_payload = std::sync::Mutex::new(None);
        let accept = |noted: &[u8]| match serde_json::from_slice::<serde_json::Value>(noted) {
            Ok(payload) => {
                if let Ok(mut slot) = noted_payload.lock() {
                    *slot = Some(payload);
                }
                true
            }
            Err(error) => {
                tracing::error!(
                    component = "llm-api-proxy",
                    operation = "proxy_note",
                    "a noted response body would not parse; delivering the provider's: {error}"
                );
                false
            }
        };
        let Some(noted) = note_complete_body_checked(injector, wire, false, &body, &accept).await
        else {
            return response;
        };
        if let Some(payload) = noted_payload
            .into_inner()
            .ok()
            .flatten()
            .or_else(|| serde_json::from_slice(&noted).ok())
        {
            let original = std::mem::replace(&mut response.payload, payload);
            response.provider_original = Some(Box::new(ProviderOriginalResponse {
                payload: original,
                sse_data: None,
            }));
        }
        response
    }

    /// The monitor-bootstrap stage of [`Self::proxy_request`] for an
    /// Anthropic Messages request: `Some` answer when the request is the
    /// session's bootstrap turn; otherwise any synthesized turn is folded out
    /// of `request.payload` before it is routed (`None`).
    async fn monitor_bootstrap_stage(&self, request: &mut ProxyRequest) -> Option<ProxyResponse> {
        use crate::monitor_bootstrap::{Interception, MessagesEndpoint, fold_synthesized_turns};
        if request.client_format != ApiFormat::Anthropic {
            return None;
        }
        let bootstrap = match Self::extract_api_key_from_headers(&request.headers) {
            Some(api_key) => self.monitor_bootstraps.read().await.get(&api_key).cloned(),
            None => None,
        };
        let Some(bootstrap) = bootstrap else {
            fold_synthesized_turns(&mut request.payload);
            return None;
        };
        match bootstrap
            .intercept(
                MessagesEndpoint::Messages,
                &request.headers,
                &mut request.payload,
            )
            .await
        {
            Interception::Respond(response) => {
                let (marker, value) = response.marker_header();
                let headers = HashMap::from([
                    (
                        "content-type".to_string(),
                        response.content_type().to_string(),
                    ),
                    (marker.to_string(), value.to_string()),
                ]);
                let sse_data = response.streaming.then(|| response.body_text());
                Some(ProxyResponse::with_defaults(
                    200,
                    response.message,
                    headers,
                    sse_data,
                ))
            }
            Interception::Rewritten | Interception::Unchanged => None,
        }
    }

    /// Get session configuration for an API key
    pub async fn get_session_config(&self, api_key: &str) -> Option<SessionConfig> {
        self.session_manager.get_session_config(api_key).await
    }

    /// Clean up expired sessions
    pub async fn cleanup_expired_sessions(&self) -> usize {
        self.session_manager.cleanup_expired_sessions().await
    }

    /// Extract API key from a ProxyRequest's headers
    fn extract_api_key_from_request(&self, request: &ProxyRequest) -> Result<Option<String>> {
        Ok(Self::extract_api_key_from_headers(&request.headers))
    }

    /// Process an API request through the proxy, and report its outcome for
    /// the `llm_proxy_request_completed` and `llm_proxy_upstream_failed` log
    /// events (`crate::request_log`).
    pub async fn proxy_request(&self, request: ProxyRequest) -> Result<ProxyResponse> {
        let request_id = request.request_id.clone();
        let model = request
            .payload
            .get("model")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned);
        // Reports the request even when its future is dropped mid-way (the
        // client went away), so every request is logged.
        let mut pending = crate::request_log::PendingRequest::new(request_id, model);
        let result = self.serve_request(request, pending.record()).await;
        pending.finish(&result);
        result
    }

    /// Serve `request`, recording in `record` who served it and what they
    /// answered.
    async fn serve_request(
        &self,
        mut request: ProxyRequest,
        record: &mut crate::request_log::RequestRecord,
    ) -> Result<ProxyResponse> {
        // Agent Notification Channel M9. A synthesized bootstrap turn never
        // reached a provider, so it is answered before the request metrics:
        // it is not a provider request and must not be counted as one.
        if let Some(response) = self.monitor_bootstrap_stage(&mut request).await {
            return Ok(response);
        }
        // Agent Notification Channel M5: fold delivered notes out of the
        // history, and decide whether the response may carry one.
        let note = self.note_request_stage(&mut request).await;

        // Spend circuit-breaker (`specs/Spend-Circuit-Breakers.md` §"Boundary
        // 1"): a refused turn never reaches a provider, so it is answered
        // before the request metrics, as a synthesized bootstrap turn is.
        let spend_gate = self.session_spend_gate(&request).await;
        if let Some(gate) = &spend_gate {
            let model = request
                .payload
                .get("model")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            if let Some(refusal) = crate::spend_gate::admit(gate, model).await? {
                return Ok(crate::spend_gate::refusal_response(refusal));
            }
        }

        // OpenTelemetry: the LLM span parents under the request's internal
        // `ah-traceparent` (the recorder's current turn) or the session
        // context. The header itself never leaves: `forwardable_client_headers`
        // strips every trace-context header before the provider request.
        let otel_span = self.telemetry.as_ref().map(|telemetry| {
            let parent =
                telemetry.parent_for(request.headers.iter().map(|(k, v)| (k.as_str(), v.as_str())));
            let operation = match request.client_format {
                ApiFormat::OpenAIResponses => "responses",
                ApiFormat::OpenAI | ApiFormat::Anthropic => "chat",
            };
            let model = request.payload.get("model").and_then(|m| m.as_str());
            telemetry.start_llm_span(parent.as_ref(), operation, model)
        });

        let start_time = std::time::Instant::now();

        // Record request metrics
        self.metrics.record_request_start(&request).await;

        // The waits the proxy absorbs inside this request, kept here (not in
        // the response) so a request that ends in an error still reports
        // them on its span.
        let mut wait_timing = RequestWaitTiming {
            // A re-send of a turn the proxy already handed back: the cap on
            // the turn's total overload hold counts from the turn's first
            // overload (HD-AREQ7). This proxy's sequences carry no session
            // id (`crate::overload_sequence`).
            overload_turn_held_since: self.overload_sequences.held_since(
                "",
                &request
                    .headers
                    .iter()
                    .map(|(name, value)| (name.clone(), value.clone()))
                    .collect::<Vec<_>>(),
            ),
            ..RequestWaitTiming::default()
        };
        let result = match request.mode {
            ProxyMode::Live => self.handle_live_request(&request, &mut wait_timing, record).await,
            ProxyMode::Scenario => {
                record.provider = Some("scenario".to_string());
                self.handle_scenario_request(&request).await
            }
        };
        record.wait_ms =
            wait_timing.credential_wait_ms.saturating_add(wait_timing.rate_limit_wait_ms);
        // HD-AREQ6: a request whose overload was handed back leaves the
        // session's held sequence the request to probe the provider with,
        // whichever way the answer is relayed. This proxy's sequences carry
        // no session id (`crate::overload_sequence`).
        if let Some(template) = wait_timing.overload_probe.take() {
            let role_headers: Vec<(String, String)> = request
                .headers
                .iter()
                .map(|(name, value)| (name.clone(), value.clone()))
                .collect();
            self.overload_sequences.refresh_probe_template("", &role_headers, template);
        }

        // Record response metrics
        let duration = start_time.elapsed();
        match &result {
            Ok(response) => {
                self.metrics.record_request_success(&request, response, duration).await;
            }
            Err(error) => {
                self.metrics.record_request_error(&request, error, duration).await;
            }
        }

        if let (Some(telemetry), Some(mut span)) = (self.telemetry.as_ref(), otel_span) {
            match &result {
                Ok(response) if response.status >= 400 => {
                    span.set_error(format!("provider responded with HTTP {}", response.status));
                }
                Ok(_) => {}
                Err(error) => span.set_error(error.to_string()),
            }
            if let Ok(response) = &result {
                span.set_attribute("http.response.status_code", i64::from(response.status));
            }
            // What the provider answered, before any note was added: the
            // streamed events, or the JSON document.
            let response_body = match &result {
                Ok(response) => match response.provider_sse_data() {
                    Some(sse) => sse.as_bytes().to_vec(),
                    None => serde_json::to_vec(response.provider_payload()).unwrap_or_default(),
                },
                Err(_) => Vec::new(),
            };
            // The session's prompt-cache stream, keyed by a hash of its key:
            // the key itself never sits in telemetry state.
            let cache_stream = Self::extract_api_key_from_headers(&request.headers)
                .map(|key| crate::metrics::credential_account_attribute(&key, true))
                .unwrap_or_default();
            let exchange = crate::metrics::LlmExchange {
                dialect: match request.client_format {
                    ApiFormat::Anthropic => ah_llm_cost::UsageDialect::AnthropicMessages,
                    ApiFormat::OpenAI => ah_llm_cost::UsageDialect::OpenAiChatCompletions,
                    ApiFormat::OpenAIResponses => ah_llm_cost::UsageDialect::OpenAiResponses,
                },
                provider_host: None,
                request: Some(&request.payload),
                request_model: request.payload.get("model").and_then(|m| m.as_str()),
                response_body: &response_body,
                latency: duration,
                waits: &wait_timing.intervals,
                credential_account: result
                    .as_ref()
                    .ok()
                    .and_then(|response| response.serving_credential_account.as_deref()),
                cache_stream: &cache_stream,
            };
            self.metrics.export(telemetry, span, &exchange);
        }

        // Settlement reads the provider's response, so it runs before a note
        // is added: the usage recorded is the provider's own.
        let result = match (result, spend_gate) {
            (Ok(mut response), Some(gate)) => {
                let body = match response.provider_sse_data() {
                    Some(sse) => sse.as_bytes().to_vec(),
                    None => serde_json::to_vec(response.provider_payload()).unwrap_or_default(),
                };
                let model = request
                    .payload
                    .get("model")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default();
                let turn = crate::spend_gate::WireTurn {
                    request_id: &request.request_id,
                    dialect: crate::spend_gate::dialect_of(request.client_format),
                    provider: crate::spend_gate::provider_of(request.client_format),
                    model,
                    credential_account: response.serving_credential_account.as_deref(),
                    body: &body,
                };
                let signals = crate::spend_gate::settle(&gate, &turn, response.status).await;
                response.spend_signals = signals;
                Ok(response)
            }
            (result, _) => result,
        };

        // The metrics above describe the provider's response; the note is
        // added after them.
        match (result, note) {
            (Ok(response), Some((injector, wire))) => {
                Ok(Self::note_response_stage(injector, wire, response).await)
            }
            (result, _) => result,
        }
    }

    /// Handle a live API request (route to real providers)
    async fn handle_live_request(
        &self,
        request: &ProxyRequest,
        wait_timing: &mut RequestWaitTiming,
        record: &mut crate::request_log::RequestRecord,
    ) -> Result<ProxyResponse> {
        // A request routed by an ended or expired session's key goes nowhere:
        // not to a local backend, not to a provider with the proxy's key.
        self.refuse_ended_session(Self::extract_api_key_from_headers(&request.headers).as_deref())
            .await?;

        // Try local backends first (if configured). `fell_through_model` is set
        // when a local backend serves the model but none could take the
        // request, so it goes to a cloud provider.
        let mut fell_through_model: Option<&str> = None;
        if let Some(backend_router) = &self.backend_router {
            if let Some(model) = request.payload.get("model").and_then(|m| m.as_str()) {
                debug!(
                    request_id = %request.request_id,
                    model = %model,
                    client_format = ?request.client_format,
                    streaming = request.streaming,
                    "Checking local backend route"
                );
                if let Some(route) =
                    backend_router.try_route(model, &request.headers, &request.payload).await
                {
                    info!(
                        request_id = %request.request_id,
                        model = %model,
                        backend = %route.backend.name,
                        backend_url = %route.backend.url,
                        "Routing request to local backend"
                    );
                    record.provider = Some(route.backend.name.clone());
                    return self.send_backend_request(&route.backend, request, record).await;
                }
                debug!(
                    request_id = %request.request_id,
                    model = %model,
                    "No local backend route selected; falling through to provider routing"
                );
                if backend_router.advertises_model(model).await {
                    fell_through_model = Some(model);
                }
            } else {
                warn!(
                    request_id = %request.request_id,
                    "Local backend router configured, but request payload has no string model field"
                );
            }
        } else {
            debug!(
                request_id = %request.request_id,
                "Local backend router not configured; using provider routing"
            );
        }

        // Check if this request has a session-based configuration
        // Looked up again: the session may have ended since the check above.
        let api_key = self.extract_api_key_from_request(request)?;
        let session_config = self.refuse_ended_session(api_key.as_deref()).await?;

        let mut provider = if let Some(session_config) = &session_config {
            // Use session-specific routing
            let session_router = DynamicRouter::new_from_session(session_config.clone()).await?;
            session_router.select_provider(request).await?
        } else {
            // Use default routing
            self.router.select_provider(request).await?
        };
        info!(
            request_id = %request.request_id,
            provider = %provider.name,
            base_url = %provider.base_url,
            "Routing request to provider"
        );
        record.provider = Some(provider.name.clone());
        if let Some(model) = fell_through_model {
            crate::log_events::log_fell_through(&request.request_id, model, &provider.name);
        }

        // ACS-M2, decision Q3: a subscription login goes out under a forged
        // client identity, so only a session with the cloaking permission
        // may take that path. Refused here, before any send, so neither the
        // credential switch nor the limit recording sees a request that was
        // never made.
        if provider.auth_mode == AuthMode::OAuthSubscription && !provider.cloaking {
            warn!(
                request_id = %request.request_id,
                provider = %provider.name,
                code = LLM_PROXY_CLOAKING_DISABLED,
                "Refusing a subscription request: the session does not allow cloaking"
            );
            return Ok(cloaking_disabled_response(&provider, request.client_format));
        }
        // Decision Q6: the agent's own headers go to the provider, with only
        // the credential replaced; a credential switch keeps them, since it
        // re-points only the provider's headers.
        provider.client_headers =
            forwardable_client_headers(&request.headers, request.client_format, &provider);

        // Convert request format if needed
        let converted_request = self.convert_request_for_provider(request, &provider).await?;
        // From here on an error is the upstream's: it could not be reached,
        // refused the request, or answered with something unreadable.
        record.sent = true;

        // Send request to provider, switching stored credentials on account
        // or quota faults when this session provided alternates. The
        // credential/rate-limit wait durations the proxy absorbs transparently
        // are accumulated here so model-wait vs proxy-wait is derivable
        // downstream (Session-Analytics M0 agent-wait-time capture).
        // Track the credentials account that actually served the request so PM1
        // per-subscription attribution is per-request (reflecting any mid-request
        // switch). Only the auto-switch path resolves an account.
        let (response, serving_credential_account) =
            if session_config.as_ref().is_some_and(|config| config.auto_switch_enabled) {
                match self
                    .send_provider_request_with_credential_switching(
                        api_key.as_deref(),
                        &provider,
                        converted_request,
                        request.client_format,
                        wait_timing,
                    )
                    .await
                {
                    Ok(served) => served,
                    Err(Error::SessionParked {
                        account,
                        reset_at_ms,
                        wait,
                        ..
                    }) => {
                        self.metrics.record_request_wait(request, wait_timing).await;
                        return Ok(session_parked_response(
                            request.client_format,
                            &account,
                            reset_at_ms,
                            wait,
                        ));
                    }
                    Err(error) => return Err(error),
                }
            } else {
                (
                    self.send_provider_request_absorbing_overload(
                        api_key.as_deref(),
                        None,
                        &provider,
                        converted_request,
                        request.client_format,
                        OverloadAccounting {
                            budget: &mut crate::overload::OverloadRetry::new(self.overload_policy)
                                .in_turn_held_since(wait_timing.overload_turn_held_since),
                            timing: wait_timing,
                        },
                    )
                    .await?,
                    None,
                )
            };

        record.upstream_status = Some(response.status);

        // Surface the structured proxy-wait so it is captured (not discarded to
        // logs, the prior behavior). The metrics collector is the proxy-side
        // sink; the emitted `LlmApiCallData` carries the same fields.
        self.metrics.record_request_wait(request, wait_timing).await;

        // Convert response back to client's expected format
        let mut final_response = self.convert_response_for_client(response, request).await?;
        // Stamp the serving account onto the response so the capture layer can
        // emit it on the `LlmApiCallData` (Platform-Analytics PM1).
        final_response.serving_credential_account = serving_credential_account;
        final_response.rate_limit_absorbed =
            wait_timing.prevented_halts.rate_limit_absorbed.clone();
        final_response.overload_delivery = wait_timing.overload_delivery;

        Ok(final_response)
    }

    /// Forward a request to a local inference backend.
    async fn send_backend_request(
        &self,
        backend: &crate::backends::backend::Backend,
        request: &ProxyRequest,
        record: &mut crate::request_log::RequestRecord,
    ) -> Result<ProxyResponse> {
        backend.increment_load();

        let url = backend.chat_completions_url();
        let backend_payload = self.convert_request_for_backend(request)?;
        info!(
            request_id = %request.request_id,
            backend = %backend.name,
            url = %url,
            "Sending request to local backend"
        );

        let mut req_builder = self
            .http_client
            .post(&url)
            .json(&backend_payload)
            .timeout(std::time::Duration::from_secs(300));

        for (key, value) in &request.headers {
            // Not the connection's or the body's own headers (the client's
            // `accept-encoding` in particular would stop reqwest decoding
            // the backend's answer), nor an account the agent claims or the
            // proxy's own control headers. The session key the backend has
            // always received is kept.
            if is_connection_or_framing_header(key)
                || is_agent_account_claim(key)
                || is_proxy_control_header(key)
                || ah_otel::trace_context::is_trace_context_header(key)
            {
                continue;
            }
            req_builder = req_builder.header(key.as_str(), value.as_str());
        }

        record.sent = true;
        let result = req_builder.send().await;

        backend.decrement_load();

        match result {
            Ok(resp) => {
                let status = resp.status().as_u16();
                // Known before the body is read, so an answer that cannot be
                // read still names the status it came with.
                record.upstream_status = Some(status);
                let success = resp.status().is_success();
                backend.circuit_breaker().record_outcome(success);
                info!(
                    request_id = %request.request_id,
                    backend = %backend.name,
                    status = status,
                    success = success,
                    "Local backend response received"
                );

                let body_text = resp.text().await.map_err(|e| Error::Provider {
                    provider: backend.name.clone(),
                    status: 0,
                    message: format!("Failed to read backend response: {}", e),
                    retry_after: None,
                    headers: HashMap::new(),
                })?;

                if success
                    && request.streaming
                    && matches!(request.client_format, ApiFormat::OpenAI)
                {
                    return Ok(ProxyResponse::with_defaults(
                        status,
                        serde_json::Value::Null,
                        HashMap::new(),
                        Some(body_text),
                    ));
                }

                let body: serde_json::Value =
                    serde_json::from_str(&body_text).map_err(|e| Error::Provider {
                        provider: backend.name.clone(),
                        status,
                        message: format!(
                            "Failed to parse backend response as JSON: {}; body: {}",
                            e, body_text
                        ),
                        retry_after: None,
                        headers: HashMap::new(),
                    })?;

                let (payload, sse_data) =
                    self.convert_response_for_backend_client(body, request)?;

                Ok(ProxyResponse::with_defaults(
                    status,
                    payload,
                    HashMap::new(),
                    sse_data,
                ))
            }
            Err(e) => {
                backend.circuit_breaker().record_outcome(false);
                warn!(
                    request_id = %request.request_id,
                    backend = %backend.name,
                    error = %e,
                    "Local backend request failed"
                );
                Err(Error::Provider {
                    provider: backend.name.clone(),
                    status: 0,
                    message: format!("Backend {} request failed: {}", backend.name, e),
                    retry_after: None,
                    headers: HashMap::new(),
                })
            }
        }
    }

    fn convert_request_for_backend(&self, request: &ProxyRequest) -> Result<serde_json::Value> {
        match request.client_format {
            ApiFormat::OpenAIResponses => {
                let normalized_payload =
                    normalize_responses_request_payload(request.payload.clone());
                let mut responses_request: ResponsesRequest =
                    serde_json::from_value(normalized_payload)?;

                // Self-hosted OpenAI-compatible servers here expose Chat Completions,
                // not the Responses API. Ask them for a non-streaming chat response
                // and synthesize Responses SSE locally if the client requested it.
                responses_request.stream = Some(false);

                let conversion = converters::responses_to_chat_request(responses_request)?;
                let mut chat_payload = serde_json::to_value(conversion.payload)?;

                // llama.cpp/vLLM-compatible servers commonly accept max_tokens,
                // while async-openai serializes Responses max_output_tokens as
                // Chat max_completion_tokens. Keep the wire payload conservative.
                if let Some(value) = chat_payload.get("max_completion_tokens").cloned() {
                    if let Some(object) = chat_payload.as_object_mut() {
                        object.remove("max_completion_tokens");
                        object.entry("max_tokens".to_string()).or_insert(value);
                    }
                }

                Ok(chat_payload)
            }
            ApiFormat::Anthropic => {
                let mut anthropic_request: anthropic::CreateMessageParams = serde_json::from_value(
                    normalize_anthropic_request_payload(request.payload.clone()),
                )?;

                // Local backends expose Chat Completions. Convert Anthropic
                // Messages through the internal Responses representation, and
                // synthesize Anthropic streaming locally if the client asked for it.
                anthropic_request.stream = Some(false);
                let mut responses_request =
                    converters::anthropic_to_responses_request(anthropic_request)?.payload;
                responses_request.stream = Some(false);
                let conversion = converters::responses_to_chat_request(responses_request)?;
                let mut chat_payload = serde_json::to_value(conversion.payload)?;

                if let Some(value) = chat_payload.get("max_completion_tokens").cloned() {
                    if let Some(object) = chat_payload.as_object_mut() {
                        object.remove("max_completion_tokens");
                        object.entry("max_tokens".to_string()).or_insert(value);
                    }
                }

                Ok(chat_payload)
            }
            ApiFormat::OpenAI => Ok(request.payload.clone()),
        }
    }

    fn convert_response_for_backend_client(
        &self,
        body: serde_json::Value,
        request: &ProxyRequest,
    ) -> Result<(serde_json::Value, Option<String>)> {
        match request.client_format {
            ApiFormat::OpenAIResponses => {
                let chat_response: openai::CreateChatCompletionResponse =
                    serde_json::from_value(body)?;
                let conversion = converters::chat_to_responses_response(chat_response)?;
                let responses_payload = serde_json::to_value(conversion.payload)?;
                let sse_data = if request.streaming {
                    Some(openai_responses_payload_to_sse(&responses_payload))
                } else {
                    None
                };
                Ok((responses_payload, sse_data))
            }
            ApiFormat::Anthropic => {
                let chat_response: openai::CreateChatCompletionResponse =
                    serde_json::from_value(body)?;
                let conversion =
                    converters::anthropic_to_openai::convert_response_to_anthropic(chat_response)?;
                let anthropic_payload = serde_json::to_value(conversion.payload)?;
                let sse_data = if request.streaming {
                    Some(anthropic_payload_to_sse(&anthropic_payload))
                } else {
                    None
                };
                Ok((anthropic_payload, sse_data))
            }
            ApiFormat::OpenAI => Ok((body, None)),
        }
    }

    /// Handle a scenario playback request
    async fn handle_scenario_request(&self, request: &ProxyRequest) -> Result<ProxyResponse> {
        self.observe_scenario_request(request).await?;

        let player = self.scenario_player.as_ref().ok_or_else(|| Error::Scenario {
            message: "Scenario playback not enabled".to_string(),
        })?;

        // A scenario role can bind its terminal response to a stable parent
        // tool-result ID. Await that causal boundary outside the player lock so
        // the child can advance its independent cursor regardless of which
        // request reaches the proxy first.
        let parent_gate = {
            let player = player.read().await;
            player.parent_wait_for_child_terminal_handle(request)
        };
        if let Some(gate) = parent_gate {
            gate.wait_for_terminal_ready(crate::scenario::CHILD_RESPONSE_HOLD_TIMEOUT)
                .await?;
        }

        // Assemble the response before deciding whether it is the disposable
        // child's terminal turn. Await its hold only after dropping the player
        // write lock so the parent can serve the interrupt concurrently.
        let (response, terminal_hold, response_delay) = {
            let mut player = player.write().await;
            let response = player.play_request(request).await?;
            let hold = player.request_post_response_hold_handle(request, &response);
            // A role's `responseDelayMs` and the served response's own `hold`
            // (Scenario-Format.md): the longer of the two applies.
            let delay = player.response_delay_for_request(request).max(player.take_response_hold());
            (response, hold, delay)
        };
        if let Some(hold) = terminal_hold {
            hold.hold_until_released(crate::scenario::CHILD_RESPONSE_HOLD_TIMEOUT).await?;
        }
        // A role's `responseDelayMs` is served here, after the player lock is
        // released, so the delayed role overlaps with other roles' playback
        // instead of serialising it.
        if let Some(delay) = response_delay {
            tokio::time::sleep(delay).await;
        }
        Ok(response)
    }

    /// Observe request metadata that applies to scenario playback without
    /// advancing the scenario timeline.
    ///
    /// Codex WebSocket warmups declare the connection's tools but explicitly
    /// request no generated response. The transport handler calls this method
    /// for those warmups so strict validation and agent-request fixture capture
    /// still see the catalog.
    pub async fn observe_scenario_request(&self, request: &ProxyRequest) -> Result<()> {
        let player = self.scenario_player.as_ref().ok_or_else(|| Error::Scenario {
            message: "Scenario playback not enabled".to_string(),
        })?;

        let mut player_guard = player.write().await;
        player_guard.log_observed_request(request).await?;

        if let Some(tools) = crate::scenario::declared_tool_definitions(&request.payload) {
            player_guard
                .validate_tool_definitions(tools, &request.payload, &request.headers)
                .await?;
        }

        Ok(())
    }

    /// Convert request to the format expected by the target provider
    async fn convert_request_for_provider(
        &self,
        request: &ProxyRequest,
        provider: &ProviderInfo,
    ) -> Result<serde_json::Value> {
        // Determine the source format from the request
        let source_format = request.client_format;

        // For now, use pass-through with basic model mapping
        // TODO: Implement full API format conversions when API compatibility is resolved
        match (source_format, provider.api_format) {
            // Anthropic request to OpenAI provider (e.g., OpenRouter)
            (ApiFormat::Anthropic, ApiFormat::OpenAI) => {
                // For OpenRouter, we can pass Anthropic requests through as-is
                // since OpenRouter supports both formats
                Ok(request.payload.clone())
            }
            (ApiFormat::OpenAIResponses, ApiFormat::OpenAI) => Ok(request.payload.clone()),
            // OpenAI request to OpenAI provider
            (ApiFormat::OpenAI, ApiFormat::OpenAI) => Ok(request.payload.clone()),
            // OpenAI request to Anthropic provider
            (ApiFormat::OpenAI, ApiFormat::Anthropic) => {
                // Pass through for now
                Ok(request.payload.clone())
            }
            (ApiFormat::OpenAIResponses, ApiFormat::Anthropic) => Ok(request.payload.clone()),
            // Anthropic request to Anthropic provider
            (ApiFormat::Anthropic, ApiFormat::Anthropic) => Ok(request.payload.clone()),
            // Default passthrough for other combinations
            _ => Ok(request.payload.clone()),
        }
    }

    /// Send request through browser backend (Electron automation).
    ///
    /// Uses the browser backend pool to reuse dispatchers across requests.
    /// Each unique (provider_type, profile_path) combination gets at most one
    /// dispatcher; concurrent requests to the same combination are serialized.
    async fn send_browser_backend_request(
        &self,
        provider: &ProviderInfo,
        request: serde_json::Value,
    ) -> Result<ProviderResponse> {
        let browser_config =
            provider.browser_backend.as_ref().ok_or_else(|| Error::BrowserBackend {
                message: "BrowserBackend provider missing browser_backend configuration"
                    .to_string(),
            })?;

        let streaming = request.get("stream").and_then(|v| v.as_bool()).unwrap_or(false);

        self.browser_backend_pool
            .dispatch(browser_config, &request, provider.api_format, streaming)
            .await
    }

    /// Send request to the provider.
    ///
    /// `client_format` is the wire format the agent spoke. The payload is
    /// forwarded unchanged ([`Self::convert_request_for_provider`]), so an
    /// OpenAI Responses request must reach the provider's `/responses`
    /// endpoint: posted at `/chat/completions` it is not a Chat Completions
    /// request and the provider rejects it.
    async fn send_provider_request(
        &self,
        provider: &ProviderInfo,
        request: serde_json::Value,
        client_format: ApiFormat,
    ) -> Result<ProviderResponse> {
        // Handle browser backend mode
        if provider.auth_mode == AuthMode::BrowserBackend {
            return self.send_browser_backend_request(provider, request).await;
        }

        // Special handling for OpenRouter provider
        if provider.name == "openrouter" {
            return self.send_openrouter_request(provider, request).await;
        }

        // Handle OAuth subscription mode routing
        if provider.auth_mode == AuthMode::OAuthSubscription {
            return self.send_subscription_request(provider, request).await;
        }

        // Construct URL based on the provider's API format. Anthropic
        // providers must be hit at /v1/messages, OpenAI-compatible ones at
        // /v1/chat/completions. Without this branch, an Anthropic provider
        // configured via prepare-session against a non-Anthropic upstream
        // (e.g., a test mock) would be POSTed at the wrong path and the
        // mock would auto-detect format from the URL as OpenAI — the
        // response shape comes back unparseable to the agent.
        let url = plain_provider_url(provider, client_format);

        // The agent's headers, the configured ones and the credential, each
        // replacing a same-named header of the one before, so exactly one
        // credential is sent (decision Q6).
        let response = self
            .http_client
            .post(&url)
            .headers(outbound_provider_headers(
                provider,
                plain_provider_credential(provider),
            ))
            .json(&request)
            .send()
            .await?;

        let status = response.status();
        let captured_headers = capture_response_headers(response.headers());
        let retry_after = retry_after_from_headers(response.headers());
        let is_sse = captured_headers
            .get("content-type")
            .map(|ct| ct.contains("text/event-stream"))
            .unwrap_or(false);
        let body = response.text().await?;

        if !status.is_success() {
            return Err(Error::Provider {
                provider: provider.name.clone(),
                status: status.as_u16(),
                message: body,
                retry_after,
                headers: captured_headers,
            });
        }

        // SSE responses (Anthropic streaming, etc.) must be carried in
        // `sse_data` and relayed to the client as a stream — parsing them
        // as JSON would fail (and previously did, with `Serialization:
        // expected value at line 1 column 1`).
        if is_sse {
            return Ok(ProviderResponse {
                status: status.as_u16(),
                body: serde_json::Value::Null,
                headers: captured_headers,
                sse_data: Some(body),
            });
        }

        Ok(ProviderResponse {
            status: status.as_u16(),
            body: serde_json::from_str(&body)?,
            headers: captured_headers,
            sse_data: None,
        })
    }

    /// [`Self::send_provider_request_recorded`], absorbing provider overloads
    /// of OpenAI Responses traffic (`specs/Halt-Discovery.md` § "Provider
    /// overload absorption", HD-AREQ1).
    ///
    /// - A `503` naming `server_is_overloaded` is retried with exponential
    ///   backoff within the [`crate::overload::OverloadPolicy`] budget.
    ///   `accounting.budget` is the request's one overload budget: the caller creates it
    ///   once per proxied request and the credential-switching loop's
    ///   429/529 overload hold charges its waits to the same tracker, so the
    ///   two never add up to more than one budget for a request.
    /// - The answer is buffered whole on this path, so the stream hold-back
    ///   is applied to the buffered stream: an overload `response.failed`
    ///   before any output event is retried like the `503`, one after output
    ///   is rewritten to carry a retry delay so the agent re-sends.
    /// - When the budget runs out, the overload is returned with a
    ///   `Retry-After`, so the agent's own bounded retries still apply.
    ///
    /// Every other answer — the non-transient classes included — is returned
    /// exactly as the provider sent it. Each transparent retry and each
    /// rewrite is counted in `accounting.timing` as an absorbed overload (a prevented
    /// halt); a hand-off is not, since the overload then reaches the agent.
    async fn send_provider_request_absorbing_overload(
        &self,
        api_key: Option<&str>,
        sending_account: Option<&str>,
        provider: &ProviderInfo,
        request: serde_json::Value,
        client_format: ApiFormat,
        accounting: OverloadAccounting<'_>,
    ) -> Result<ProviderResponse> {
        let OverloadAccounting {
            budget: retry,
            timing,
        } = accounting;
        use crate::overload::{BufferedStreamVerdict, inspect_buffered_stream};

        if client_format != ApiFormat::OpenAIResponses {
            return self
                .send_provider_request_recorded(
                    api_key,
                    sending_account,
                    provider,
                    request,
                    client_format,
                )
                .await;
        }
        let policy = self.overload_policy;
        loop {
            let result = self
                .send_provider_request_recorded(
                    api_key,
                    sending_account,
                    provider,
                    request.clone(),
                    client_format,
                )
                .await;
            let wait = match result {
                Err(Error::Provider {
                    provider: provider_name,
                    status,
                    message,
                    retry_after,
                    mut headers,
                }) if crate::overload::is_overload_error_response(status, message.as_bytes()) => {
                    match retry.next_wait() {
                        Some(wait) => wait,
                        None => {
                            // Hand the overload to the agent with a delay
                            // (keeping one the provider supplied).
                            let retry_after = retry_after
                                .filter(|delay| !delay.is_zero())
                                .unwrap_or(Duration::from_secs(retry.handoff_retry_after_secs()));
                            let retry_after_secs = retry_after.as_secs().max(1);
                            headers.insert("retry-after".to_string(), retry_after_secs.to_string());
                            let handoff =
                                crate::overload_sequence::HandOff::of(retry, retry_after_secs);
                            headers.insert(
                                OVERLOAD_HANDOFF_MARKER.to_string(),
                                encode_overload_handoff(&handoff),
                            );
                            timing.overload_delivery =
                                Some(crate::overload_sequence::Delivered::HandOff(handoff));
                            timing.overload_probe =
                                self.overload_probe_template(provider, &request, client_format);
                            // As a retryable server error, so the agent's own
                            // retries apply ([`crate::overload::RETRYABLE_HANDOFF_CODE`]).
                            let message = crate::overload::retryable_overload_error_body(
                                message.as_bytes(),
                                retry_after_secs,
                            )
                            .and_then(|body| String::from_utf8(body).ok())
                            .unwrap_or(message);
                            warn!(
                                provider = %provider_name,
                                attempts = retry.attempts(),
                                waited_ms = retry.waited().as_millis(),
                                retry_after_secs = retry_after.as_secs(),
                                "Overload retry budget exhausted; handing the overload to the agent with Retry-After"
                            );
                            return Err(Error::Provider {
                                provider: provider_name,
                                status,
                                message,
                                retry_after: Some(retry_after),
                                headers,
                            });
                        }
                    }
                }
                Ok(mut response) if response.sse_data.is_some() => {
                    let sse = response.sse_data.take().unwrap_or_default();
                    let retry_after_secs = retry.handoff_retry_after_secs();
                    let verdict = inspect_buffered_stream(
                        &sse,
                        policy.hold_back_bytes,
                        retry_after_secs,
                        true,
                    );
                    let wait = match verdict {
                        BufferedStreamVerdict::RetryBeforeOutput => retry.next_wait(),
                        BufferedStreamVerdict::Relay { .. } => None,
                    };
                    if let Some(wait) = wait {
                        wait
                    } else {
                        // Relay the stream: rewritten after output (an absorbed
                        // overload the agent now retries itself), or rewritten
                        // as the hand-off once the budget is spent.
                        let handoff = matches!(verdict, BufferedStreamVerdict::RetryBeforeOutput);
                        let BufferedStreamVerdict::Relay { sse, rewritten } =
                            inspect_buffered_stream(
                                &sse,
                                policy.hold_back_bytes,
                                retry_after_secs,
                                false,
                            )
                        else {
                            unreachable!("a stream inspected without retry is always relayed");
                        };
                        if rewritten > 0 {
                            if handoff {
                                warn!(
                                    provider = %provider.name,
                                    attempts = retry.attempts(),
                                    retry_after_secs,
                                    "Overload retry budget exhausted; handing the stream's overload to the agent with a retry delay"
                                );
                                // The overload reaches the agent, so the
                                // retries before it prevented no halt (the
                                // metric counts a throttle "retried
                                // transparently until success",
                                // `specs/Prevented-Halts-Metric.md`).
                                timing.prevented_halts.rate_limit_absorbed = None;
                                timing.overload_delivery =
                                    Some(crate::overload_sequence::Delivered::HandOff(
                                        crate::overload_sequence::HandOff::of(
                                            retry,
                                            retry_after_secs,
                                        ),
                                    ));
                                timing.overload_probe =
                                    self.overload_probe_template(provider, &request, client_format);
                            } else {
                                warn!(
                                    provider = %provider.name,
                                    retry_after_secs,
                                    "Overload after output; rewrote response.failed with a retry delay so the agent re-sends"
                                );
                                // A Responses overload `response.failed`.
                                timing.add_rate_limit_absorb_attempt(
                                    0,
                                    ah_rest_api_contract::ProxyHoldReason::Overload,
                                );
                                timing.overload_delivery =
                                    Some(crate::overload_sequence::Delivered::RewrittenAfterOutput);
                            }
                        }
                        response.sse_data = Some(sse);
                        return Ok(response);
                    }
                }
                other => return other,
            };
            warn!(
                provider = %provider.name,
                attempt = retry.attempts(),
                wait_ms = wait.as_millis(),
                cumulative_wait_ms = retry.waited().as_millis(),
                "Provider overloaded (server_is_overloaded); holding the request and retrying"
            );
            timing.add_rate_limit_wait(wait);
            // `server_is_overloaded`, as a `503` or a `response.failed`.
            timing.add_rate_limit_absorb_attempt(
                wait.as_millis() as u64,
                ah_rest_api_contract::ProxyHoldReason::Overload,
            );
            tokio::time::sleep(wait).await;
        }
    }

    /// The probe template of a Responses request `request` that was sent
    /// to `provider` and whose overload is handed back to the agent
    /// (`crate::overload_probe`): the URL and headers
    /// [`Self::send_provider_request`] sends it with, the credential
    /// included, and the request reduced to a probe. `None` for a provider
    /// path the probe does not send (a browser backend, OpenRouter, a
    /// subscription login that may not be cloaked or is not the ChatGPT
    /// backend): a probe of such a session reports `failed`, and the
    /// recorder sends no prompt.
    fn overload_probe_template(
        &self,
        provider: &ProviderInfo,
        request: &serde_json::Value,
        client_format: ApiFormat,
    ) -> Option<crate::overload_probe::ProbeTemplate> {
        if provider.auth_mode == AuthMode::BrowserBackend || provider.name == "openrouter" {
            return None;
        }
        let (url, headers) = if provider.auth_mode == AuthMode::OAuthSubscription {
            if !provider.cloaking
                || !matches!(
                    provider.api_format,
                    ApiFormat::OpenAI | ApiFormat::OpenAIResponses
                )
            {
                return None;
            }
            let api_key = provider.api_key.as_deref().unwrap_or("");
            let mut headers = reqwest::header::HeaderMap::new();
            for (name, value) in chatgpt_subscription_headers(provider, api_key) {
                if let (Ok(name), Ok(value)) = (
                    reqwest::header::HeaderName::from_bytes(name.as_bytes()),
                    reqwest::header::HeaderValue::from_str(&value),
                ) {
                    headers.append(name, value);
                }
            }
            (
                subscription_mode::CHATGPT_BACKEND_API_URL.to_string(),
                headers,
            )
        } else {
            (
                plain_provider_url(provider, client_format),
                outbound_provider_headers(provider, plain_provider_credential(provider)),
            )
        };
        crate::overload_probe::ProbeTemplate::new(
            self.http_client.clone(),
            url.parse().ok()?,
            headers,
            request,
        )
    }

    /// [`Self::send_provider_request`], recording the limit headers of the
    /// response, successful or not, for the account whose credential the
    /// request carried (Account Limits Dashboard AL2, spec § Rank 1).
    ///
    /// `sending_account` is that account when the caller tracks it: the
    /// credential-switching loop knows which account `provider`'s headers
    /// carry (it installed them), so its attribution cannot be moved by a
    /// switch that another request of the same session makes meanwhile.
    /// Otherwise (or for the `"primary"` placeholder) the session's serving
    /// account is read, before the request is sent, so a failover that
    /// completes while it is in flight cannot re-attribute its headers. The
    /// recording never changes the result.
    async fn send_provider_request_recorded(
        &self,
        api_key: Option<&str>,
        sending_account: Option<&str>,
        provider: &ProviderInfo,
        request: serde_json::Value,
        client_format: ApiFormat,
    ) -> Result<ProviderResponse> {
        let recording = match api_key {
            Some(api_key) => self.limit_recording(api_key, sending_account, &provider.name).await,
            None => None,
        };
        let result = self.send_provider_request(provider, request, client_format).await;
        if let Some((recorder, account)) = recording {
            let headers = match &result {
                Ok(response) => Some(&response.headers),
                // A refused credential records nothing (AL-INVALID-FIX).
                Err(Error::Provider {
                    status, headers, ..
                }) if !crate::account_limits::response_refuses_credential(*status) => Some(headers),
                Err(_) => None,
            };
            if let Some(headers) = headers {
                recorder.record_response(&account, provider_credential_shape(provider), headers);
            }
        }
        result
    }

    /// The reset fallback for a limit response of `provider_name` that names
    /// no reset time, for the account `sending_account` names (the session's
    /// serving account for the `"primary"` placeholder): the spent window of
    /// the account limits store of the session's daemon database, at `now_ms`
    /// (milestone AL9; [`AccountLimitWindows::exhausted_window`]). A session
    /// whose binding names no database has no fallback.
    async fn cached_rate_limits(
        &self,
        api_key: &str,
        sending_account: &str,
        provider_name: &str,
        now_ms: u64,
    ) -> Option<ah_credentials::RateLimitInfo> {
        let windows = self.limit_windows.read().await.get(api_key).cloned()?;
        let account =
            self.attributed_account(api_key, Some(sending_account), provider_name).await?;
        windows
            .exhausted_window(&account, i64::try_from(now_ms).unwrap_or(i64::MAX))
            .await
    }

    /// The limit recorder a prepared session's responses are recorded with
    /// (Account Limits Dashboard AL2, AL26), when it has one: what the
    /// response path uses, for diagnostics and tests.
    pub async fn session_limit_recorder(&self, api_key: &str) -> Option<Arc<AccountLimitRecorder>> {
        self.limit_recorders.read().await.get(api_key).cloned()
    }

    /// The session's limit-header recorder and the account its next request
    /// to `provider_name` is attributed to, when it has both.
    async fn limit_recording(
        &self,
        api_key: &str,
        sending_account: Option<&str>,
        provider_name: &str,
    ) -> Option<(Arc<AccountLimitRecorder>, String)> {
        let recorder = self.limit_recorders.read().await.get(api_key).cloned()?;
        let account = self.attributed_account(api_key, sending_account, provider_name).await?;
        Some((recorder, account))
    }

    /// The account a request of the session to `provider_name` is attributed
    /// to: `sending_account` when it names one, else (for `None` or the
    /// `"primary"` placeholder) the session's serving account.
    async fn attributed_account(
        &self,
        api_key: &str,
        sending_account: Option<&str>,
        provider_name: &str,
    ) -> Option<String> {
        match sending_account.filter(|account| *account != "primary") {
            Some(account) => Some(account.to_string()),
            None => self.session_manager.serving_account(api_key, provider_name).await,
        }
    }

    /// Send the request, transparently switching credentials on account/quota
    /// faults. Returns the response paired with the credentials account that
    /// ACTUALLY served the successful response (Platform-Analytics PM1) — this
    /// reflects any mid-request switch, so downstream token attribution is
    /// per-request rather than per-session.
    ///
    /// A rate/usage-limit or credential fault goes through the `RAR5`
    /// wait-out decision ([`decide_rate_limit_action`]): a limit whose reset is
    /// within `wait-out-session-limit-up-to` (or that no permitted alternate
    /// could serve) is waited out on the same account — holding this request
    /// when the wait fits the agent's client timeout, parking the session
    /// `Dormant` until the reset otherwise ([`Error::SessionParked`]) — and
    /// any other is switched strictly within the session's repository LLM
    /// policy, re-binding the session's durable `associated_account`.
    async fn send_provider_request_with_credential_switching(
        &self,
        api_key: Option<&str>,
        provider: &ProviderInfo,
        request: serde_json::Value,
        client_format: ApiFormat,
        timing: &mut RequestWaitTiming,
    ) -> Result<(ProviderResponse, Option<String>)> {
        let Some(api_key) = api_key else {
            return Ok((
                self.send_provider_request_absorbing_overload(
                    None,
                    None,
                    provider,
                    request,
                    client_format,
                    OverloadAccounting {
                        budget: &mut crate::overload::OverloadRetry::new(self.overload_policy)
                            .in_turn_held_since(timing.overload_turn_held_since),
                        timing,
                    },
                )
                .await?,
                None,
            ));
        };

        let mut active_provider = provider.clone();
        let mut active_account = self
            .session_manager
            .active_credential_account(api_key, &active_provider.name)
            .await
            .unwrap_or_else(|| "primary".to_string());
        let (wait_policy, binding) =
            self.session_manager.rate_limit_handling(api_key).await.unwrap_or_default();
        let ledger = self.session_ledgers.read().await.get(api_key).cloned();
        let mut transient_retries = 0;
        let mut overload_attempts: u32 = 0;
        // The request's one overload budget, shared by the `server_is_overloaded`
        // absorption (`send_provider_request_absorbing_overload`) and the
        // 429/529 capacity hold below: each charges its waits here, so a
        // request whose overloads alternate between the two shapes is still
        // held for at most one budget (`specs/Halt-Discovery.md` § "Provider
        // overload absorption").
        let mut overload_retry = crate::overload::OverloadRetry::new(self.overload_policy)
            .in_turn_held_since(timing.overload_turn_held_since);
        // RAR5: an in-flight hold in progress (the account it waits on), and
        // the hold time this request has already spent.
        let mut holding_on: Option<String> = None;
        let mut total_held = Duration::ZERO;
        let mut holds: u32 = 0;

        loop {
            let error = match self
                .send_provider_request_absorbing_overload(
                    Some(api_key),
                    Some(&active_account),
                    &active_provider,
                    request.clone(),
                    client_format,
                    OverloadAccounting {
                        budget: &mut overload_retry,
                        timing: &mut *timing,
                    },
                )
                .await
            {
                // The account currently active is the one that served this
                // successful response (including after any prior switch below).
                Ok(response) => {
                    // Decision Q95: a success heals a suspect or unhealthy
                    // account.
                    let health_account = self.health_account(api_key, &active_provider.name).await;
                    self.account_health.record_success(&active_provider.name, &health_account);
                    if let Some(account) = holding_on.take() {
                        self.record_wait_completed(
                            ledger.as_deref(),
                            &account,
                            ah_domain_types::RateLimitWaitOutcome::ResumedSameAccount,
                        )
                        .await;
                    }
                    return Ok((response, Some(active_account)));
                }
                Err(error) => error,
            };

            let Error::Provider {
                status,
                message,
                retry_after,
                headers,
                ..
            } = error
            else {
                return Err(error);
            };

            // An OpenAI `server_is_overloaded` 503 that reaches this point
            // has already been retried to the end of the overload budget by
            // `send_provider_request_absorbing_overload`, which handed it over
            // for the agent (marked, and recoded as a retryable error).
            // Retrying it again here (the overload and transient-error paths
            // below) would multiply that budget, and no other account can
            // serve a provider-side capacity problem.
            if headers.contains_key(OVERLOAD_HANDOFF_MARKER)
                || crate::overload::is_overload_error_response(status, message.as_bytes())
            {
                return Err(Error::Provider {
                    provider: active_provider.name,
                    status,
                    message,
                    retry_after,
                    headers,
                });
            }

            // Decision Q95: every provider `401` is evidence about the
            // account's health, recorded before anything decides. Only an
            // unhealthy account's `401` moves the session (below).
            let health_account = self.health_account(api_key, &active_provider.name).await;
            if status == 401 {
                self.account_health.record_auth_failure(
                    &active_provider.name,
                    &health_account,
                    &message,
                );
            }

            let account_label = self
                .session_manager
                .active_account_label(api_key, &active_provider.name)
                .await
                .unwrap_or_else(|| active_account.clone());
            let now_ms = unix_now_ms();
            let cached_limits = self
                .cached_rate_limits(api_key, &active_account, &active_provider.name, now_ms)
                .await;
            let fault = ah_credentials::classify_upstream_fault(
                status,
                &headers,
                &message,
                now_ms,
                cached_limits.as_ref(),
            );

            // Capacity-overload handling takes precedence over the existing
            // credential-switching path. This is the failure shape we see in
            // production Claude Code sessions: Anthropic returns a 429 (or
            // 529) signaling fleet-wide throttling, often with a
            // `Retry-After` header. Honoring the wait here hides the
            // throttle from the agent, which would otherwise observe a
            // synthetic stop event and halt the turn until the user types
            // "please resume work". A time-bounded account limit is never an
            // overload (RAR5): it goes to the wait-out decision below.
            let overload_wait = match fault {
                ah_credentials::UpstreamFault::Overload { .. } => {
                    overload_retry_wait(status, &message, retry_after)
                }
                _ => None,
            };
            if let Some(suggested) = overload_wait {
                overload_attempts += 1;
                let wait = suggested.min(OVERLOAD_RETRY_BUDGET);
                let prospective_total = overload_retry.waited().saturating_add(wait);
                if overload_attempts > OVERLOAD_RETRY_MAX_ATTEMPTS
                    || prospective_total > OVERLOAD_RETRY_BUDGET
                    || !overload_retry.charge_hold(wait)
                {
                    warn!(
                        provider = %active_provider.name,
                        status,
                        attempts = overload_attempts,
                        total_wait_ms = overload_retry.waited().as_millis(),
                        prospective_wait_ms = wait.as_millis(),
                        "Overload retry budget exhausted; surfacing upstream error"
                    );
                    return Err(Error::Provider {
                        provider: active_provider.name,
                        status,
                        message,
                        retry_after,
                        headers,
                    });
                }
                warn!(
                    provider = %active_provider.name,
                    status,
                    attempt = overload_attempts,
                    wait_ms = wait.as_millis(),
                    cumulative_wait_ms = overload_retry.waited().as_millis(),
                    "Honoring upstream capacity throttle; holding request open"
                );
                // Structured proxy-wait capture: this held-open interval is
                // rate-limit-absorb time the agent waited (Session-Analytics M0).
                timing.add_rate_limit_wait(wait);
                // Objective prevented-halt evidence: one absorbed-throttle
                // attempt for this request. All attempts fold into one episode
                // (Session-Analytics M1, dedup key = upstream_request_id).
                // Whether the held answer was a rate limit or an overload is
                // read from it (Session-Analytics M7 D2).
                timing.add_rate_limit_absorb_attempt(
                    wait.as_millis() as u64,
                    crate::overload::hold_reason(status, &message),
                );
                tokio::time::sleep(wait).await;
                continue;
            }

            match classify_error(status, &message) {
                ErrorClassification::CredentialError => {}
                ErrorClassification::TransientError
                    if transient_retries < TRANSIENT_PROVIDER_RETRY_LIMIT =>
                {
                    transient_retries += 1;
                    let delay = Duration::from_millis(
                        TRANSIENT_PROVIDER_RETRY_BASE_DELAY_MS * transient_retries as u64,
                    );
                    warn!(
                        provider = %active_provider.name,
                        account = %active_account,
                        status,
                        transient_retry = transient_retries,
                        delay_ms = delay.as_millis(),
                        "Retrying transient provider error with the same credential"
                    );
                    tokio::time::sleep(delay).await;
                    continue;
                }
                ErrorClassification::TransientError | ErrorClassification::PermanentError => {
                    return Err(Error::Provider {
                        provider: active_provider.name,
                        status,
                        message,
                        retry_after,
                        headers,
                    });
                }
            }

            // Time the transparent credential rotation (refresh + switch): this
            // is proxy-wait the agent incurred, captured as structured data so
            // model-wait vs proxy-wait is derivable (Session-Analytics M0).
            let credential_switch_started = Instant::now();

            // Reload the registry first: it refreshes the primary account's
            // home token and confines the alternates to the session's policy,
            // so the wait-out decision sees the alternates that really exist.
            if let Err(error) = self
                .session_manager
                .refresh_dynamic_credentials_for_provider(api_key, &active_provider.name)
                .await
            {
                warn!(
                    provider = %active_provider.name,
                    error = %error,
                    "Failed to refresh dynamic credentials before switching; falling back to cached alternates"
                );
            }
            // SDS7: a data source the agent read since launch narrows which
            // accounts may receive this session's requests. Read the session
            // row's governing set now, so the decision below only sees
            // alternates every such source allows. When it cannot be read,
            // no switch to another account is made (below): the binding's
            // copy may predate a read, so it cannot vouch for an alternate.
            let mut governing_set_unread = false;
            if let Some(ledger) = ledger.as_deref() {
                match ledger.governing_data_sources().await {
                    Ok(governing) => {
                        self.session_manager
                            .refresh_governing_data_sources(api_key, governing)
                            .await;
                    }
                    Err(error) => {
                        governing_set_unread = true;
                        warn!(
                            error = %format!("{error:#}"),
                            "Could not read the session's data-source governing set before \
                             switching; no switch to another account will be made"
                        );
                    }
                }
            }

            // Step 1 of the decision rule: when the agent refreshed the
            // account's own token (the AH-managed home credential reloaded
            // above), retry with it before waiting or switching accounts.
            let refreshed = if self
                .session_manager
                .has_permitted_credential(api_key, &active_provider.name, SameAccount::Only)
                .await
            {
                self.session_manager
                    .switch_to_next_permitted_credential(
                        api_key,
                        &active_provider.name,
                        SameAccount::TryFirst,
                    )
                    .await
            } else {
                None
            };
            if let Some((credential, _)) = refreshed {
                timing.add_credential_wait(credential_switch_started.elapsed());
                info!(
                    provider = %active_provider.name,
                    account = %credential.account_name,
                    status,
                    "Retrying with the account's refreshed credential"
                );
                active_account = credential.account_name.clone();
                active_provider = provider_with_credential_set(&active_provider, &credential);
                transient_retries = 0;
                continue;
            }
            // Decision Q95: a `401` to an account that is not (yet)
            // unhealthy moves nothing. The session keeps its account; this
            // one request is sent once more on a permitted alternate (a
            // detour), so the agent does not see a fault that may be
            // transient. The detour's answer, success or fault, goes to the
            // agent. With no alternate the `401` goes to the agent. An
            // unhealthy account's `401` falls through to the switch below.
            if status == 401
                && !self.account_health.is_unhealthy(&active_provider.name, &health_account)
            {
                timing.add_credential_wait(credential_switch_started.elapsed());
                // SDS7: an unread governing set cannot vouch for another
                // account, so no detour either.
                let alternate = if governing_set_unread {
                    None
                } else {
                    self.session_manager
                        .peek_permitted_credential(
                            api_key,
                            &active_provider.name,
                            SameAccount::Exclude,
                        )
                        .await
                };
                let Some(alternate) = alternate else {
                    info!(
                        provider = %active_provider.name,
                        account = %account_label,
                        "the account answered 401 but is not unhealthy and no permitted \
                         alternate exists; passing the 401 to the agent"
                    );
                    return Err(Error::Provider {
                        provider: active_provider.name,
                        status,
                        message,
                        retry_after,
                        headers,
                    });
                };
                info!(
                    provider = %active_provider.name,
                    from = %account_label,
                    to = %alternate.account_name,
                    "the account answered 401 but is not unhealthy; detouring this request once"
                );
                let detour_provider = provider_with_credential_set(&active_provider, &alternate);
                let result = self
                    .send_provider_request_absorbing_overload(
                        Some(api_key),
                        Some(&alternate.account_name),
                        &detour_provider,
                        request.clone(),
                        client_format,
                        OverloadAccounting {
                            budget: &mut overload_retry,
                            timing: &mut *timing,
                        },
                    )
                    .await;
                if let Some(account) = holding_on.take() {
                    self.record_wait_completed(
                        ledger.as_deref(),
                        &account,
                        ah_domain_types::RateLimitWaitOutcome::SwitchedAfterRetryFailure,
                    )
                    .await;
                }
                return match result {
                    Ok(response) => {
                        self.account_health
                            .record_success(&active_provider.name, &alternate.account_name);
                        Ok((response, Some(alternate.account_name)))
                    }
                    Err(error) => {
                        if let Error::Provider {
                            status: 401,
                            message,
                            ..
                        } = &error
                        {
                            self.account_health.record_auth_failure(
                                &active_provider.name,
                                &alternate.account_name,
                                message,
                            );
                        }
                        Err(error)
                    }
                };
            }
            let has_permitted_alternate = self
                .session_manager
                .has_permitted_alternate(api_key, &active_provider.name)
                .await;
            let decision =
                decide_rate_limit_action(&fault, now_ms, &wait_policy, has_permitted_alternate);
            let limit_window = match &fault {
                ah_credentials::UpstreamFault::TimeBoundedLimit(reset) => {
                    reset.limiting_window().map(|window| window.label().to_string())
                }
                _ => None,
            };
            let provider_label = binding
                .as_ref()
                .and_then(|binding| binding.provider.clone())
                .unwrap_or_else(|| active_provider.name.clone());

            let reason = match decision {
                RateLimitDecision::WaitOut {
                    wait,
                    reset_at_ms,
                    mode,
                    cause,
                } => {
                    timing.add_credential_wait(credential_switch_started.elapsed());
                    let hold = mode == ah_domain_types::RateLimitWaitMode::HoldInFlight
                        && holds < RATE_LIMIT_MAX_HOLDS_PER_REQUEST
                        && total_held.saturating_add(wait) <= wait_policy.client_hold_limit;
                    let mode = if hold {
                        ah_domain_types::RateLimitWaitMode::HoldInFlight
                    } else {
                        ah_domain_types::RateLimitWaitMode::ParkDormant
                    };
                    let waiting =
                        ah_domain_types::SessionAccountEvent::SessionWaitingForRateLimitReset {
                            account: account_label.clone(),
                            provider: Some(provider_label.clone()),
                            limit_window: limit_window.clone(),
                            reset_at_ms,
                            wait_seconds: wait.as_secs(),
                            mode,
                        };
                    if hold {
                        info!(
                            provider = %active_provider.name,
                            account = %account_label,
                            status,
                            wait_ms = wait.as_millis(),
                            ?cause,
                            "Waiting out the account's rate/usage limit with the request held in flight"
                        );
                        if holding_on.is_none() {
                            if let Some(ledger) = ledger.as_deref() {
                                if let Err(error) = ledger.record_waiting(&waiting, now_ms).await {
                                    warn!(error = %format!("{error:#}"), "Could not record SessionWaitingForRateLimitReset");
                                }
                            }
                        }
                        holding_on = Some(account_label.clone());
                        holds += 1;
                        total_held = total_held.saturating_add(wait);
                        timing.add_rate_limit_wait(wait);
                        tokio::time::sleep(wait).await;
                        transient_retries = 0;
                        continue;
                    }
                    // Park: the wait is longer than the agent's client would
                    // keep this request open.
                    let Some(ledger) = ledger.as_deref() else {
                        warn!(
                            provider = %active_provider.name,
                            account = %account_label,
                            wait_ms = wait.as_millis(),
                            "The rate/usage-limit wait exceeds the agent's client timeout and this proxy session has no Agent Harbor session to park; surfacing the limit to the agent"
                        );
                        return Err(Error::Provider {
                            provider: active_provider.name,
                            status,
                            message,
                            retry_after,
                            headers,
                        });
                    };
                    match ledger.park(&waiting, now_ms).await {
                        Ok(_) => {
                            info!(
                                provider = %active_provider.name,
                                account = %account_label,
                                session_id = %ledger.session_id(),
                                reset_at_ms,
                                ?cause,
                                "Parked the session Dormant until its account's rate/usage limit resets"
                            );
                            return Err(Error::SessionParked {
                                provider: active_provider.name,
                                account: account_label,
                                reset_at_ms,
                                wait,
                                status,
                                message,
                            });
                        }
                        Err(error) => {
                            warn!(
                                error = %format!("{error:#}"),
                                "Could not park the session; surfacing the limit to the agent"
                            );
                            return Err(Error::Provider {
                                provider: active_provider.name,
                                status,
                                message,
                                retry_after,
                                headers,
                            });
                        }
                    }
                }
                RateLimitDecision::SwitchAccount { reason } => reason,
                RateLimitDecision::FailClosed => {
                    timing.add_credential_wait(credential_switch_started.elapsed());
                    return Err(Error::CredentialsExhausted {
                        provider: active_provider.name,
                        message: format!(
                            "HTTP {} credential fault with no remaining alternate credentials permitted by the session's repository LLM policy: {}",
                            status, message
                        ),
                    });
                }
                RateLimitDecision::NotACredentialFault => {
                    timing.add_credential_wait(credential_switch_started.elapsed());
                    return Err(Error::Provider {
                        provider: active_provider.name,
                        status,
                        message,
                        retry_after,
                        headers,
                    });
                }
            };

            let same_account = if reason == ah_domain_types::AccountLineageReason::RateLimit {
                SameAccount::Exclude
            } else {
                SameAccount::TryFirst
            };
            let switch_result = self
                .session_manager
                .switch_credential_reversibly(api_key, &active_provider.name, same_account)
                .await;
            timing.add_credential_wait(credential_switch_started.elapsed());

            let Some((credential, switch_count, before_switch)) = switch_result else {
                return Err(Error::CredentialsExhausted {
                    provider: active_provider.name,
                    message: format!(
                        "HTTP {} credential fault with no remaining alternate credentials: {}",
                        status, message
                    ),
                });
            };

            // A hold whose retry failed again ends here: the switcher moves on.
            if let Some(account) = holding_on.take() {
                self.record_wait_completed(
                    ledger.as_deref(),
                    &account,
                    ah_domain_types::RateLimitWaitOutcome::SwitchedAfterRetryFailure,
                )
                .await;
            }
            // RAR5: re-bind the session's durable `associated_account` and
            // record `SessionAccountSwitched` (a switch to another credential
            // of the same account is not a re-binding).
            if credential.account_name != account_label {
                if let Some(ledger) = ledger.as_deref() {
                    // SDS7: the session row is the authority on the governing
                    // set, so a switch it did not accept is not made. It
                    // refuses an account outside a source the agent read
                    // (`disjoint-data-source-policy`); a set that could not be
                    // read above, or a write that failed, leaves the account
                    // unchecked, which is refused the same way. Either way the
                    // previous credential is put back and the request fails
                    // closed: it must not reach an account the row has not
                    // vouched for.
                    let refusal = if governing_set_unread {
                        Some(
                            "the session's data-source governing set could not be read".to_string(),
                        )
                    } else {
                        match ledger
                            .record_switch(
                                &credential.account_name,
                                Some(&provider_label),
                                reason,
                                unix_now_ms(),
                            )
                            .await
                        {
                            Ok(_) => None,
                            Err(error)
                                if crate::rate_limit_wait::is_data_source_policy_refusal(
                                    &error,
                                ) =>
                            {
                                Some(error.to_string())
                            }
                            Err(error) => Some(format!(
                                "the switch could not be recorded on the session row, so its \
                                 data-source governing set could not check it: {error:#}"
                            )),
                        }
                    };
                    if let Some(why) = refusal {
                        self.session_manager
                            .undo_credential_switch(api_key, &active_provider.name, before_switch)
                            .await;
                        warn!(
                            to_account = %credential.account_name,
                            reason = %why,
                            "Not switching the session to another account"
                        );
                        return Err(Error::CredentialsExhausted {
                            provider: active_provider.name,
                            message: format!(
                                "HTTP {status} credential fault and no alternate account is \
                                 permitted: {why}"
                            ),
                        });
                    }
                }
            }

            let event = CredentialSwitchEvent {
                provider: active_provider.name.clone(),
                from_account: active_account,
                to_account: credential.account_name.clone(),
                trigger_status: status,
                session_switch_count: switch_count,
            };
            warn!("{}", event);
            // Objective prevented-halt evidence: a transparent rotation whose
            // retried upstream call will (on the next loop iteration) succeed
            // without forwarding the fault to the agent. Promoted from the
            // `warn!` above to typed data the prevented-halts metric counts
            // (Session-Analytics M1). The retry outcome is confirmed by the loop
            // continuing to a successful `Ok(response)` return; a rotation that
            // then exhausts credentials returns early above and is not recorded.
            timing.add_rotation(CredentialRotation {
                provider: event.provider.clone(),
                account_rotated_to: event.to_account.clone(),
                trigger_status: status,
            });

            active_account = credential.account_name.clone();
            active_provider = provider_with_credential_set(&active_provider, &credential);
            transient_retries = 0;
        }
    }

    /// The name account health (decision Q95) knows the account serving
    /// `provider_name` for the session by: its name
    /// ([`SessionManager::serving_account`]), shared by every session using
    /// it. An account the launcher did not name gets a name of its own
    /// session (a hash of the session key, which never leaves the process),
    /// so the `401`s of two sessions' unnamed accounts are never pooled.
    async fn health_account(&self, api_key: &str, provider_name: &str) -> String {
        if let Some(account) = self.session_manager.serving_account(api_key, provider_name).await {
            return account;
        }
        use std::hash::{Hash as _, Hasher as _};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        api_key.hash(&mut hasher);
        format!("unnamed-{:016x}", hasher.finish())
    }

    /// Advance the health clock of decision Q95 by `ms` (tests: the
    /// persistence window is minutes long).
    #[cfg(test)]
    fn advance_account_health_clock(&self, ms: i64) {
        self.account_health.clock_offset_ms.fetch_add(ms, Ordering::Relaxed);
    }

    /// Record `SessionRateLimitWaitCompleted` (best effort: the request goes
    /// on whether or not the event could be written).
    async fn record_wait_completed(
        &self,
        ledger: Option<&SessionAccountLedger>,
        account: &str,
        outcome: ah_domain_types::RateLimitWaitOutcome,
    ) {
        if let Some(ledger) = ledger {
            if let Err(error) = ledger.record_wait_completed(account, outcome, unix_now_ms()).await
            {
                warn!(error = %format!("{error:#}"), "Could not record SessionRateLimitWaitCompleted");
            }
        }
    }

    /// Send request using OAuth subscription mode credentials.
    ///
    /// This handles both Anthropic Claude Code OAuth and OpenAI ChatGPT subscription modes:
    ///
    /// - **Anthropic**: Uses `Authorization: Bearer` with special beta headers and transforms
    ///   tool names to the Claude Code format.
    /// - **OpenAI**: Routes to `chatgpt.com/backend-api/codex/responses` with Codex CLI headers.
    async fn send_subscription_request(
        &self,
        provider: &ProviderInfo,
        mut request: serde_json::Value,
    ) -> Result<ProviderResponse> {
        // `handle_live_request` refuses such a session before it gets here;
        // this keeps the forged path closed for any other caller (ACS-M2,
        // decision Q3).
        if !provider.cloaking {
            return Err(Error::Authentication {
                message: format!(
                    "{LLM_PROXY_CLOAKING_DISABLED}: provider {} does not allow cloaking",
                    provider.name
                ),
            });
        }
        let api_key = provider.api_key.as_deref().unwrap_or("");

        match provider.api_format {
            ApiFormat::Anthropic => {
                // Transform tool names for Claude Code subscription mode
                subscription_mode::transform_request_tool_names(&mut request);

                // Build Anthropic OAuth headers
                let oauth_headers = subscription_mode::build_anthropic_oauth_headers(api_key);

                // Construct URL for Anthropic messages endpoint
                let url = format!("{}/v1/messages", provider.base_url.trim_end_matches('/'));

                let mut request_builder =
                    self.http_client.post(&url).header("Content-Type", "application/json");

                // Add OAuth headers (these override any provider headers for auth)
                for (key, value) in &oauth_headers {
                    request_builder = request_builder.header(key, value);
                }

                // Add any additional provider headers (except auth-related ones)
                for (key, value) in &provider.headers {
                    let key_lower = key.to_lowercase();
                    if key_lower != "authorization"
                        && key_lower != "x-api-key"
                        && key_lower != "anthropic-beta"
                        && key_lower != "anthropic-version"
                        && key_lower != "user-agent"
                    {
                        request_builder = request_builder.header(key, value);
                    }
                }

                let response = request_builder.json(&request).send().await?;
                let status = response.status();
                let captured_headers = capture_response_headers(response.headers());
                let retry_after = retry_after_from_headers(response.headers());
                let body = response.text().await?;

                if !status.is_success() {
                    return Err(Error::Provider {
                        provider: provider.name.clone(),
                        status: status.as_u16(),
                        message: body,
                        retry_after,
                        headers: captured_headers,
                    });
                }

                Ok(ProviderResponse {
                    status: status.as_u16(),
                    body: serde_json::from_str(&body)?,
                    headers: captured_headers,
                    sse_data: None,
                })
            }
            ApiFormat::OpenAI | ApiFormat::OpenAIResponses => {
                // Route to ChatGPT backend API for subscription mode
                let url = subscription_mode::CHATGPT_BACKEND_API_URL;

                let mut request_builder =
                    self.http_client.post(url).header("Content-Type", "application/json");
                for (key, value) in chatgpt_subscription_headers(provider, api_key) {
                    request_builder = request_builder.header(key, value);
                }

                let response = request_builder.json(&request).send().await?;
                let status = response.status();
                let captured_headers = capture_response_headers(response.headers());
                let retry_after = retry_after_from_headers(response.headers());
                let body = response.text().await?;

                if !status.is_success() {
                    return Err(Error::Provider {
                        provider: provider.name.clone(),
                        status: status.as_u16(),
                        message: body,
                        retry_after,
                        headers: captured_headers,
                    });
                }

                Ok(ProviderResponse {
                    status: status.as_u16(),
                    body: serde_json::from_str(&body)?,
                    headers: captured_headers,
                    sse_data: None,
                })
            }
        }
    }

    /// Send request to OpenRouter using HTTP API
    async fn send_openrouter_request(
        &self,
        provider: &ProviderInfo,
        request: serde_json::Value,
    ) -> Result<ProviderResponse> {
        let url = format!("{}/chat/completions", provider.base_url);

        // As in `send_provider_request`: the agent's headers, then
        // OpenRouter's configured ones, then the one credential.
        let credential = (
            "authorization",
            format!("Bearer {}", provider.api_key.as_deref().unwrap_or("")),
        );
        let response = self
            .http_client
            .post(&url)
            .headers(outbound_provider_headers(provider, Some(credential)))
            .json(&request)
            .send()
            .await?;

        let status = response.status();
        let captured_headers = capture_response_headers(response.headers());
        let retry_after = retry_after_from_headers(response.headers());
        let body = response.text().await?;

        if !status.is_success() {
            return Err(Error::Provider {
                provider: provider.name.clone(),
                status: status.as_u16(),
                message: body,
                retry_after,
                headers: captured_headers,
            });
        }

        Ok(ProviderResponse {
            status: status.as_u16(),
            body: serde_json::from_str(&body)?,
            headers: captured_headers,
            sse_data: None,
        })
    }

    /// Convert provider response back to client's expected format
    async fn convert_response_for_client(
        &self,
        response: ProviderResponse,
        original_request: &ProxyRequest,
    ) -> Result<ProxyResponse> {
        // For now, return provider response as-is
        // TODO: Implement proper response format conversions when API compatibility is resolved
        match original_request.client_format {
            ApiFormat::Anthropic => {
                // For demonstration, return OpenRouter response as-is
                // In practice, this would need conversion back to Anthropic format
                Ok(ProxyResponse::with_defaults(
                    response.status,
                    response.body,
                    response.headers,
                    response.sse_data,
                ))
            }
            ApiFormat::OpenAI | ApiFormat::OpenAIResponses => {
                // Client expects OpenAI format, provider should return OpenAI format
                Ok(ProxyResponse::with_defaults(
                    response.status,
                    response.body,
                    response.headers,
                    response.sse_data,
                ))
            }
        }
    }

    /// The session key the proxy routes a request with these headers
    /// ([`request_headers_for_proxy`]) by: the key a `/prepare-session`
    /// names, if it prepared one. The forwarding proxy's client
    /// authentication admits a prepared session by it
    /// ([`crate::client_auth`]).
    pub fn session_api_key(headers: &HashMap<String, String>) -> Option<String> {
        Self::extract_api_key_from_headers(headers)
    }

    /// Extract API key from request headers
    fn extract_api_key_from_headers(headers: &HashMap<String, String>) -> Option<String> {
        if let Some(auth_header) = headers.get("authorization") {
            if let Some(bearer_token) = auth_header.strip_prefix("Bearer ") {
                return Some(bearer_token.to_string());
            }
        }
        if let Some(api_key) = headers.get("api-key") {
            return Some(api_key.to_string());
        }
        if let Some(api_key) = headers.get("x-api-key") {
            return Some(api_key.to_string());
        }
        None
    }

    /// Handle a GET /v1/models request.
    ///
    /// In scenario mode, returns a synthetic models list derived from the config.
    /// In live mode, forwards the request to the upstream provider.
    pub async fn list_models(&self, headers: &HashMap<String, String>) -> Result<ProxyResponse> {
        if self.is_scenario_mode() {
            self.list_models_scenario().await
        } else {
            self.list_models_live(headers).await
        }
    }

    /// Scenario mode: return synthetic OpenAI-format models list from config.
    async fn list_models_scenario(&self) -> Result<ProxyResponse> {
        let config = self.config.read().await;
        let default_provider = &config.routing.default_provider;

        let mut models = if config.scenario.agent_type.as_deref() == Some("grok") {
            vec![ah_domain_types::model_defaults::provider_model("xai")]
        } else if let Some(provider) = config.providers.get(default_provider) {
            if !provider.models.is_empty() {
                provider.models.clone()
            } else {
                vec![ah_domain_types::model_defaults::provider_model(
                    default_provider,
                )]
            }
        } else {
            vec![ah_domain_types::model_defaults::provider_model(
                default_provider,
            )]
        };

        for extra in &config.scenario.catalog_models {
            if !models.contains(extra) {
                models.push(extra.clone());
            }
        }
        let copilot = config.scenario.agent_type.as_deref() == Some("copilot");
        let model_objects: Vec<serde_json::Value> = models
            .iter()
            .map(|m| {
                let mut info = Self::build_model_info(m);
                if copilot {
                    Self::add_copilot_model_fields(&mut info, m);
                }
                info
            })
            .collect();

        Ok(ProxyResponse::with_defaults(
            200,
            serde_json::json!({
                "object": "list",
                // Standard OpenAI format uses "data"; Codex v0.118+ expects "models".
                "data": model_objects,
                "models": model_objects
            }),
            HashMap::new(),
            None,
        ))
    }

    /// Add the fields a GitHub Copilot model catalog entry has to a catalog
    /// entry, for a Copilot CLI client: the chat capability with its limits
    /// and supports, an enabled policy and the model picker. Copilot CLI
    /// 1.0.105 given `--model` for a model its catalog did not list ran
    /// another (SAC-M8, 2026-12-09), so a scenario server that should serve
    /// a Copilot CLI launch its configured model lists that model
    /// (`--catalog-model`) in the shape of a Copilot catalog entry.
    fn add_copilot_model_fields(info: &mut serde_json::Value, model_slug: &str) {
        let Some(object) = info.as_object_mut() else {
            return;
        };
        object.insert("name".into(), model_slug.into());
        object.insert("vendor".into(), "agent-harbor".into());
        object.insert("version".into(), model_slug.into());
        object.insert("preview".into(), false.into());
        object.insert("model_picker_enabled".into(), true.into());
        object.insert(
            "capabilities".into(),
            serde_json::json!({
                "family": model_slug,
                "object": "model_capabilities",
                "type": "chat",
                "tokenizer": "o200k_base",
                "limits": {
                    "max_context_window_tokens": 128000,
                    "max_output_tokens": 16384,
                    "max_prompt_tokens": 128000
                },
                "supports": {
                    "streaming": true,
                    "tool_calls": true,
                    "parallel_tool_calls": true
                }
            }),
        );
        object.insert(
            "policy".into(),
            serde_json::json!({ "state": "enabled", "terms": "" }),
        );
        object.insert(
            "supported_endpoints".into(),
            serde_json::json!(["/chat/completions"]),
        );
    }

    /// Build a model info object compatible with the Codex `ModelInfo` struct.
    ///
    /// Codex v0.118+ deserializes the models response strictly — every field in
    /// the `ModelInfo` struct must be present. This returns a minimal but valid
    /// model descriptor for a given slug.
    fn build_model_info(model_slug: &str) -> serde_json::Value {
        serde_json::json!({
            "id": model_slug,
            "object": "model",
            "created": 0,
            "owned_by": "local",
            "slug": model_slug,
            "display_name": model_slug,
            "description": null,
            "default_reasoning_level": null,
            "supported_reasoning_levels": [],
            "shell_type": "default",
            "visibility": "list",
            "supported_in_api": true,
            "priority": 99,
            "availability_nux": null,
            "upgrade": null,
            "base_instructions": "",
            "model_messages": null,
            "supports_reasoning_summaries": false,
            "default_reasoning_summary": "auto",
            "support_verbosity": false,
            "default_verbosity": null,
            "apply_patch_tool_type": null,
            "web_search_tool_type": "text",
            "truncation_policy": { "mode": "bytes", "limit": 10000 },
            "supports_parallel_tool_calls": false,
            "supports_image_detail_original": false,
            "context_window": 128000,
            "auto_compact_token_limit": null,
            "effective_context_window_percent": 95,
            "experimental_supported_tools": [],
            "input_modalities": ["text"],
            "prefer_websockets": false,
            "supports_search_tool": false
        })
    }

    /// Live mode: forward GET /v1/models to the upstream provider.
    async fn list_models_live(&self, headers: &HashMap<String, String>) -> Result<ProxyResponse> {
        if let Some(backend_router) = &self.backend_router {
            let mut backend_models = backend_router.all_models().await;
            if backend_models.is_empty() {
                warn!(
                    "Local backend router is configured, but no healthy backend models are currently indexed; refreshing model index"
                );
                backend_router.registry.refresh_models().await;
                backend_models = backend_router.all_models().await;
            }
            if !backend_models.is_empty() {
                let model_objects: Vec<serde_json::Value> = backend_models
                    .iter()
                    .filter_map(|model| model.get("id").and_then(|id| id.as_str()))
                    .map(Self::build_model_info)
                    .collect();
                info!(
                    model_count = model_objects.len(),
                    "Serving /v1/models from local backend registry"
                );
                return Ok(ProxyResponse::with_defaults(
                    200,
                    serde_json::json!({
                        "object": "list",
                        "data": model_objects,
                        "models": model_objects,
                    }),
                    HashMap::new(),
                    None,
                ));
            }

            warn!(
                "Local backend router is configured, but no healthy backend models are currently indexed after refresh; falling through to provider /v1/models"
            );
        }

        let api_key = Self::extract_api_key_from_headers(headers);

        let session_config = self.refuse_ended_session(api_key.as_deref()).await?;

        let config = self.config.read().await;

        // Determine provider name from session or global config
        let provider_name = if let Some(ref sc) = session_config {
            sc.default_provider.clone()
        } else {
            config.routing.default_provider.clone()
        };

        // Get provider config from session or global config
        let provider_config = if let Some(ref sc) = session_config {
            sc.providers.get(&provider_name).cloned()
        } else {
            config.providers.get(&provider_name).cloned()
        };

        let provider_config = provider_config.ok_or_else(|| Error::Routing {
            message: format!("Provider '{}' not found in configuration", provider_name),
        })?;

        // Drop the config lock before making the HTTP request
        drop(config);

        info!(
            provider = %provider_config.name,
            base_url = %provider_config.base_url,
            "Requesting /v1/models from provider"
        );
        let mut response = self.send_models_request(&provider_config).await?;

        // Merge in models from local backends if configured.
        if let Some(backend_router) = &self.backend_router {
            let backend_models = backend_router.all_models().await;
            if !backend_models.is_empty() {
                if let Some(data) = response.payload.get_mut("data").and_then(|d| d.as_array_mut())
                {
                    data.extend(backend_models.clone());
                }
                if let Some(models) =
                    response.payload.get_mut("models").and_then(|m| m.as_array_mut())
                {
                    models.extend(backend_models);
                }
            }
        }

        Ok(response)
    }

    /// Send GET /models (or /v1/models) to a provider and return its response.
    async fn send_models_request(
        &self,
        provider: &crate::config::ProviderConfig,
    ) -> Result<ProxyResponse> {
        // Construct the models URL from the provider's base_url
        let url = if provider.base_url.contains("/v1") {
            format!("{}/models", provider.base_url.trim_end_matches('/'))
        } else {
            format!("{}/v1/models", provider.base_url.trim_end_matches('/'))
        };

        let mut request_builder = self.http_client.get(&url);

        // Add authentication based on provider name
        if let Some(api_key) = &provider.api_key {
            match provider.name.to_lowercase().as_str() {
                "anthropic" => {
                    request_builder = request_builder.header("x-api-key", api_key);
                }
                _ => {
                    request_builder = request_builder.bearer_auth(api_key);
                }
            }
        }

        // Add any additional headers from the provider config
        for (key, value) in &provider.headers {
            request_builder = request_builder.header(key, value);
        }

        let response = request_builder.send().await?;
        let status = response.status();
        let captured_headers = capture_response_headers(response.headers());
        let retry_after = retry_after_from_headers(response.headers());
        let body = response.text().await?;

        if !status.is_success() {
            return Err(Error::Provider {
                provider: provider.name.clone(),
                status: status.as_u16(),
                message: body,
                retry_after,
                headers: captured_headers,
            });
        }

        Ok(ProxyResponse::with_defaults(
            status.as_u16(),
            serde_json::from_str(&body)?,
            captured_headers,
            None,
        ))
    }

    /// Get current configuration
    pub async fn config(&self) -> ProxyConfig {
        self.config.read().await.clone()
    }

    /// Update configuration
    pub async fn update_config(&self, config: ProxyConfig) -> Result<()> {
        config.validate()?;
        *self.config.write().await = config;
        Ok(())
    }

    /// Get metrics collector
    pub fn metrics(&self) -> &Arc<MetricsCollector> {
        &self.metrics
    }

    /// How many sessions `/prepare-session` prepared and are still held.
    pub async fn prepared_session_count(&self) -> usize {
        self.session_manager.session_count().await
    }

    /// The longest a prepared session lives (`--session-max-lifetime`).
    pub fn session_max_lifetime(&self) -> Duration {
        self.session_manager.max_lifetime()
    }

    /// What `api_key` names ([`SessionManager::lookup`]): a use of a live
    /// session, [`SessionLookup::Ended`] for an ended or expired one.
    pub async fn session_lookup(&self, api_key: &str) -> SessionLookup {
        self.session_manager.lookup(api_key).await
    }

    /// Refuse a request routed by the key of a session that has ended or
    /// expired, so it is never served with the proxy's own configuration.
    /// A request a prepared session admitted ([`admitted_session`]) needs
    /// that session live, even once its ended key is no longer remembered.
    async fn refuse_ended_session(&self, api_key: Option<&str>) -> Result<Option<SessionConfig>> {
        if let Some(admitted) = admitted_session() {
            if !matches!(
                self.session_manager.lookup(&admitted).await,
                SessionLookup::Live(_)
            ) {
                return Err(session_ended_error());
            }
        }
        let Some(api_key) = api_key else {
            return Ok(None);
        };
        match self.session_manager.lookup(api_key).await {
            SessionLookup::Live(config) => Ok(Some(*config)),
            SessionLookup::Unknown => Ok(None),
            SessionLookup::Ended => Err(session_ended_error()),
        }
    }

    /// Start removing prepared sessions once they are idle past the idle
    /// timeout or older than the maximum lifetime, sweeping every half of the
    /// shorter of the two (at least every 100 ms, at most hourly), for as
    /// long as this proxy lives.
    pub fn spawn_session_reaper(&self) -> tokio::task::JoinHandle<()> {
        let shorter = self.session_manager.idle_timeout().min(self.session_manager.max_lifetime());
        let every = (shorter / 2).clamp(Duration::from_millis(100), Duration::from_secs(60 * 60));
        self.session_manager.spawn_reaper(every)
    }

    /// The local inference backends, when `--backends` configured any.
    pub fn local_backends(&self) -> &[Arc<crate::backends::backend::Backend>] {
        self.backend_router
            .as_ref()
            .map(|router| router.registry.backends())
            .unwrap_or(&[])
    }

    /// Check if scenario playback is enabled
    pub fn scenario_enabled(&self) -> bool {
        self.scenario_player.is_some()
    }
}

/// Request to be processed by the proxy
#[derive(Debug, Clone)]
pub struct ProxyRequest {
    /// Client's expected API format
    pub client_format: ApiFormat,
    /// Proxy mode (live or scenario)
    pub mode: ProxyMode,
    /// Request payload
    pub payload: serde_json::Value,
    /// Request headers
    pub headers: std::collections::HashMap<String, String>,
    /// Request ID for tracking
    pub request_id: String,
    /// Whether client requested streaming response
    pub streaming: bool,
}

/// Proxy mode
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxyMode {
    /// Route to live providers
    Live,
    /// Use scenario playback
    Scenario,
}

/// Response from the proxy
#[derive(Debug, Clone)]
pub struct ProxyResponse {
    /// HTTP status code
    pub status: u16,
    /// Response payload
    pub payload: serde_json::Value,
    /// Response headers
    pub headers: std::collections::HashMap<String, String>,
    /// SSE data for streaming responses (optional)
    pub sse_data: Option<String>,
    /// The credentials account the proxy actually served this request with
    /// (Platform-Analytics PM1). Reflects any mid-request credential switch that
    /// the auto-switch path performed, so downstream attribution is per-request.
    /// `None` on paths that do not resolve an account (local backends,
    /// no-auto-switch sessions). Defaults to `None` via
    /// [`ProxyResponse::with_defaults`].
    pub serving_credential_account: Option<String>,
    /// The provider's response as it was before the proxy added an Agent
    /// Harbor note to it (Agent Notification Channel M5), `None` when no note
    /// was added. `payload`/`sse_data` are what the agent is delivered; every
    /// consumer that reports *provider* output — expected tool events, LLM
    /// API call capture — reads [`Self::provider_payload`] and
    /// [`Self::provider_sse_data`] instead, so a note is never reported as
    /// something the model produced.
    pub provider_original: Option<Box<ProviderOriginalResponse>>,
    /// The provider overloads the proxy absorbed while serving this request
    /// (`specs/Halt-Discovery.md` § "Provider overload absorption"), `None`
    /// when there were none. The transport handler turns it into the
    /// prevented-halt notification the recorder writes to the AHR file.
    pub rate_limit_absorbed: Option<RateLimitAbsorbed>,
    /// An overload of this request that reached the agent as a hand-off with
    /// a retry delay or as a rewrite after output
    /// (`RequestWaitTiming::overload_delivery`); `None` otherwise. The
    /// transport handler reports the delivery to the session's held overload
    /// sequence (`crate::overload_sequence`).
    pub overload_delivery: Option<crate::overload_sequence::Delivered>,
    /// The spend signals of the turn this response settled
    /// (`specs/Spend-Circuit-Breakers.md` §"Boundary 1", item 3): a warning
    /// at the soft threshold, a breaker trip at the hard one. Empty when the
    /// session is not gated or nothing crossed. The transport forwards them
    /// to the session's recorder and supervisor.
    pub spend_signals: Vec<crate::spend_gate::SpendSignal>,
}

/// The provider's own response beside a noted one
/// ([`ProxyResponse::provider_original`]).
#[derive(Debug, Clone)]
pub struct ProviderOriginalResponse {
    /// The provider's payload.
    pub payload: serde_json::Value,
    /// The provider's SSE data, for a streamed response.
    pub sse_data: Option<String>,
}

impl ProxyResponse {
    /// Build a [`ProxyResponse`] with no attributed serving credentials account
    /// (the common case for paths that do not track credential switching). PM1
    /// added [`ProxyResponse::serving_credential_account`]; this constructor
    /// keeps the many existing call sites terse and consistent.
    pub fn with_defaults(
        status: u16,
        payload: serde_json::Value,
        headers: std::collections::HashMap<String, String>,
        sse_data: Option<String>,
    ) -> Self {
        Self {
            status,
            payload,
            headers,
            sse_data,
            serving_credential_account: None,
            provider_original: None,
            spend_signals: Vec::new(),
            rate_limit_absorbed: None,
            overload_delivery: None,
        }
    }

    /// The provider's payload: the delivered one unless a note was added.
    pub fn provider_payload(&self) -> &serde_json::Value {
        self.provider_original
            .as_ref()
            .map_or(&self.payload, |original| &original.payload)
    }

    /// The provider's SSE data: the delivered one unless a note was added.
    pub fn provider_sse_data(&self) -> Option<&str> {
        match &self.provider_original {
            Some(original) => original.sse_data.as_deref(),
            None => self.sse_data.as_deref(),
        }
    }
}

/// Provider information
#[derive(Debug, Clone)]
pub struct ProviderInfo {
    /// Provider name
    pub name: String,
    /// Base URL
    pub base_url: String,
    /// API format used by this provider
    pub api_format: ApiFormat,
    /// API key
    pub api_key: Option<String>,
    /// Additional headers
    pub headers: std::collections::HashMap<String, String>,
    /// Authentication mode for this provider.
    /// When set to `OAuthSubscription`, enables subscription credential proxying
    /// with special header injection, User-Agent spoofing, and endpoint routing.
    /// When set to `BearerToken`, leaves routing unchanged and injects an
    /// opaque provider-native bearer credential.
    pub auth_mode: AuthMode,
    /// Whether an `OAuthSubscription` credential may be sent under the
    /// forged client identity of [`crate::subscription_mode`] (ACS-M2,
    /// decision Q3); see [`ProviderDefinition::cloaking`].
    pub cloaking: bool,
    /// The agent's own request headers that are forwarded to this provider
    /// (decision Q6), as [`forwardable_client_headers`] selected them for
    /// the request being served; empty outside a request. The provider's
    /// configured headers and the credential are set over them.
    pub client_headers: Vec<(String, String)>,
    /// Browser backend configuration (when auth_mode is BrowserBackend).
    pub browser_backend: Option<BrowserBackendConfig>,
}

/// Response from a provider
#[derive(Debug, Clone)]
pub struct ProviderResponse {
    /// HTTP status code
    pub status: u16,
    /// Response body
    pub body: serde_json::Value,
    /// Response headers
    pub headers: std::collections::HashMap<String, String>,
    /// SSE data for streaming responses (browser backend only)
    pub sse_data: Option<String>,
}

/// The proxy-attributable wait a single request incurred while the proxy
/// transparently recovered inside it (Session-Analytics M0 agent-wait-time
/// capture). Both durations are time the AGENT waited that was the proxy's
/// doing, not the model's; surfacing them as structured data is what lets
/// `ah_analytics::wait_time` decompose model-wait vs proxy-wait rather than
/// inferring from a response-receipt timestamp alone.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RequestWaitTiming {
    /// Cumulative time spent rotating/refreshing credentials transparently, ms.
    pub credential_wait_ms: u64,
    /// Cumulative time spent absorbing 429/529 capacity throttles (holding +
    /// retrying) transparently, ms.
    pub rate_limit_wait_ms: u64,
    /// Objective prevented-halt evidence accumulated over this request's
    /// transparent recovery (credential rotations that succeeded, capacity
    /// throttles that were absorbed). Promoted from `warn!`-only logs to typed
    /// data the recorder turns into `SessionEvent`s the prevented-halts metric
    /// counts (Session-Analytics M1, see
    /// `specs/Prevented-Halts-Metric.md`).
    pub prevented_halts: PreventedHaltEvidence,
    /// An overload of this Responses request that reached the agent as the
    /// hand-off or as a rewrite after output (`crate::overload_sequence`):
    /// the transport handler reports it to the session's held sequence once
    /// the answer is relayed. `None` when neither happened.
    pub overload_delivery: Option<crate::overload_sequence::Delivered>,
    /// The probe template of the request, when its overload was handed
    /// back to the agent ([`LlmApiProxy::overload_probe_template`]): kept
    /// for the session's held sequence, which a recorder's provider probe
    /// reads (`crate::overload_probe`).
    pub overload_probe: Option<crate::overload_probe::ProbeTemplate>,
    /// When the agent turn this request belongs to began to be held, when
    /// it is a re-send of a turn whose overload the proxy handed back (the
    /// start of the session's open held sequence): the cap on one turn's
    /// total hold counts from it ([`crate::overload::OverloadRetry::in_turn_held_since`]).
    pub overload_turn_held_since: Option<std::time::SystemTime>,
    /// Each wait above as a wall-clock interval, in the order it happened:
    /// the `ah.proxy.credential_wait` / `ah.proxy.rate_limit_wait` child
    /// spans of the request's LLM span (`specs/OpenTelemetry-Observability-Export.md`).
    pub intervals: Vec<crate::metrics::WaitInterval>,
}

/// Objective prevented-halt evidence the proxy accumulates while recovering a
/// single upstream request transparently.
///
/// This is the promotion of the proxy's already-computed
/// [`CredentialSwitchEvent`] + absorbed-throttle data from `warn!` logs to typed
/// objective events. It is deliberately *not* a "halting prevention" event: it
/// carries the objective facts (which account we rotated to, how many throttle
/// attempts we absorbed) that the prevented-halts derivation selects and counts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PreventedHaltEvidence {
    /// Successful transparent credential rotations, in order. Each entry is the
    /// account we rotated **to** whose retried upstream call then succeeded.
    /// One `ProxyCredentialRotated` objective event per entry.
    pub rotations: Vec<CredentialRotation>,
    /// The absorbed-throttle episode for this request, if any 429/529 was held
    /// and retried transparently. `Some` ⇒ one `ProxyRateLimitAbsorbed` event.
    pub rate_limit_absorbed: Option<RateLimitAbsorbed>,
}

/// A single successful transparent credential rotation (objective).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CredentialRotation {
    /// Provider name (e.g. `anthropic`).
    pub provider: String,
    /// The account rotated **to** (dedup-key component).
    pub account_rotated_to: String,
    /// The upstream status that triggered the rotation (401/403/429).
    pub trigger_status: u16,
}

/// The absorbed 429/529 capacity-throttle episode for one request (objective).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RateLimitAbsorbed {
    /// Number of throttle attempts absorbed for this request.
    pub attempts: u32,
    /// Cumulative wall-clock the proxy held the request open, ms.
    pub cumulative_wait_ms: u64,
    /// What the held answer that opened the episode was: a rate limit or an
    /// overload ([`crate::overload::hold_reason`]). The prevented-halts
    /// metric counts the episode as `proxy.rate_limit` or `proxy.overload`
    /// by it (Session-Analytics M7 D2). The first held answer decides: it is
    /// the one that made the proxy hold the request.
    pub reason: ah_rest_api_contract::ProxyHoldReason,
}

impl RequestWaitTiming {
    /// Record additional credential-rotation wait that has just ended (the
    /// switch paths call this with the elapsed time of the switch).
    pub fn add_credential_wait(&mut self, d: Duration) {
        self.credential_wait_ms = self.credential_wait_ms.saturating_add(d.as_millis() as u64);
        self.intervals.push(crate::metrics::WaitInterval::ended_now(
            crate::metrics::WaitPhase::Credential,
            d,
        ));
    }

    /// Record additional rate-limit-absorb wait that starts now: every
    /// caller records the hold and then sleeps for exactly `d`.
    pub fn add_rate_limit_wait(&mut self, d: Duration) {
        self.rate_limit_wait_ms = self.rate_limit_wait_ms.saturating_add(d.as_millis() as u64);
        self.intervals.push(crate::metrics::WaitInterval::starting_now(
            crate::metrics::WaitPhase::RateLimit,
            d,
        ));
    }

    /// Record a successful transparent credential rotation (objective evidence
    /// the prevented-halts metric counts).
    pub fn add_rotation(&mut self, rotation: CredentialRotation) {
        self.prevented_halts.rotations.push(rotation);
    }

    /// Record one absorbed throttle attempt for this request, whose held
    /// answer was `reason`. The first call opens the episode (and its reason
    /// is the episode's); subsequent calls accumulate into the same episode
    /// so all retries of one request fold into a single prevented-halt count.
    pub fn add_rate_limit_absorb_attempt(
        &mut self,
        wait_ms: u64,
        reason: ah_rest_api_contract::ProxyHoldReason,
    ) {
        let episode = self.prevented_halts.rate_limit_absorbed.get_or_insert(RateLimitAbsorbed {
            attempts: 0,
            cumulative_wait_ms: 0,
            reason,
        });
        episode.attempts = episode.attempts.saturating_add(1);
        episode.cumulative_wait_ms = episode.cumulative_wait_ms.saturating_add(wait_ms);
    }
}

impl PreventedHaltEvidence {
    /// Materialize the accumulated objective evidence into the recorded
    /// [`ah_rest_api_contract::SessionEvent`]s the prevented-halts metric reads.
    ///
    /// `upstream_request_id` is the id of the upstream request this evidence
    /// belongs to (the metric's dedup-key component); `timestamp` is the Unix
    /// second to stamp on the emitted events. Called by the recorder layer once
    /// the overall request has succeeded — a rotation/absorb whose request
    /// ultimately failed is never surfaced here (the proxy returns early on
    /// exhaustion), matching the spec's "retried call succeeded" condition.
    pub fn to_session_events(
        &self,
        upstream_request_id: &str,
        timestamp: u64,
    ) -> Vec<ah_rest_api_contract::SessionEvent> {
        let mut events = Vec::new();
        for rotation in &self.rotations {
            events.push(
                ah_rest_api_contract::SessionEvent::proxy_credential_rotated(
                    upstream_request_id,
                    rotation.provider.clone(),
                    rotation.account_rotated_to.clone(),
                    rotation.trigger_status,
                    timestamp,
                ),
            );
        }
        if let Some(absorbed) = &self.rate_limit_absorbed {
            // The hold, then the reason that refines it (Session-Analytics
            // M7 D2).
            events.extend(
                ah_rest_api_contract::SessionEvent::proxy_rate_limit_absorbed_pair(
                    upstream_request_id,
                    absorbed.attempts,
                    absorbed.cumulative_wait_ms,
                    absorbed.reason,
                    timestamp,
                ),
            );
        }
        events
    }
}

// ============================================================================
// M9 Strategy 3: Credential Switching Helpers
// ============================================================================

/// Why a wait-out keeps the session's account (`RAR-AREQ8`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitOutCause {
    /// The reset is at most `wait-out-session-limit-up-to` away: waiting keeps
    /// the account's warm prompt cache.
    WithinThreshold,
    /// The reset is further away, but no alternate the session's repository
    /// LLM policy permits is available, so waiting is the only way to keep
    /// working without leaking to a forbidden account.
    NoPermittedAlternate,
}

/// What the automated credential switcher does about a credential fault
/// (`specs/Credentials-Management.md` § "Decision Rule on Rate/Usage-Limit
/// Faults").
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RateLimitDecision {
    /// Keep the session's `associated_account` and wait `wait` for the reset
    /// at `reset_at_ms`: hold the in-flight request when the wait fits the
    /// agent's client timeout, else park the session `Dormant` until then.
    WaitOut {
        /// $\Delta t = t_{\text{reset}} - t_{\text{now}}$.
        wait: Duration,
        /// $t_{\text{reset}}$, Unix milliseconds.
        reset_at_ms: u64,
        /// Hold in flight or park.
        mode: ah_domain_types::RateLimitWaitMode,
        /// Why the account is kept.
        cause: WaitOutCause,
    },
    /// Rotate to the best permitted alternate now and re-bind the session to
    /// it.
    SwitchAccount {
        /// The lineage reason the switch records.
        reason: ah_domain_types::AccountLineageReason,
    },
    /// No reset time and no permitted alternate: fail closed rather than
    /// leaking the request to a forbidden account.
    FailClosed,
    /// Not a rate/usage-limit or credential fault (an overload, a request
    /// error): not the switcher's to decide.
    NotACredentialFault,
}

/// Decide between waiting a fault out on the session's account and switching
/// (`RAR-AREQ8`):
///
/// - a limit with a known reset $t_{\text{reset}}$ — whether a 5-hour session
///   limit or a 7-day weekly limit, the check is the same
///   $\Delta t = t_{\text{reset}} - t_{\text{now}} \le N$ — is waited out when
///   $N > 0$ and $\Delta t \le N$, or when no permitted alternate exists;
///   otherwise the session switches;
/// - a wait-out holds the in-flight request when
///   $\Delta t \le T_{\text{client\_max}}(\text{agent})$ and parks the session
///   `Dormant` until $t_{\text{reset}}$ otherwise;
/// - a fault without a reset time (a 429 without one, a 401/403
///   authentication failure) switches when a permitted alternate exists and
///   fails closed otherwise.
pub fn decide_rate_limit_action(
    fault: &ah_credentials::UpstreamFault,
    now_ms: u64,
    policy: &RateLimitWaitPolicy,
    has_permitted_alternate: bool,
) -> RateLimitDecision {
    use ah_credentials::UpstreamFault;
    use ah_domain_types::{AccountLineageReason, RateLimitWaitMode};
    match fault {
        UpstreamFault::TimeBoundedLimit(reset) => {
            let wait = reset.wait_from(now_ms);
            let within_threshold =
                !policy.wait_out_up_to.is_zero() && wait <= policy.wait_out_up_to;
            if within_threshold || !has_permitted_alternate {
                RateLimitDecision::WaitOut {
                    wait,
                    reset_at_ms: reset.reset_at_ms,
                    mode: if wait <= policy.client_hold_limit {
                        RateLimitWaitMode::HoldInFlight
                    } else {
                        RateLimitWaitMode::ParkDormant
                    },
                    cause: if within_threshold {
                        WaitOutCause::WithinThreshold
                    } else {
                        WaitOutCause::NoPermittedAlternate
                    },
                }
            } else {
                RateLimitDecision::SwitchAccount {
                    reason: AccountLineageReason::RateLimit,
                }
            }
        }
        UpstreamFault::LimitWithoutReset if has_permitted_alternate => {
            RateLimitDecision::SwitchAccount {
                reason: AccountLineageReason::RateLimit,
            }
        }
        UpstreamFault::AuthFailure { .. } if has_permitted_alternate => {
            RateLimitDecision::SwitchAccount {
                reason: AccountLineageReason::AuthFailure,
            }
        }
        UpstreamFault::LimitWithoutReset | UpstreamFault::AuthFailure { .. } => {
            RateLimitDecision::FailClosed
        }
        UpstreamFault::Overload { .. } | UpstreamFault::Other => {
            RateLimitDecision::NotACredentialFault
        }
    }
}

/// Classification of provider errors for credential switching decisions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorClassification {
    /// Credential-level error: should switch to alternate credential.
    /// Includes: 401 Unauthorized, 403 Forbidden (account-level), 429 Rate Limited (quota exhausted).
    CredentialError,
    /// Transient server error: should retry with same credential after backoff.
    /// Includes: 500, 502, 503, 504 server errors.
    TransientError,
    /// Permanent error: should propagate to caller immediately.
    /// Includes: 400 Bad Request, 404 Not Found, etc.
    PermanentError,
}

/// Classify an HTTP status code for credential switching decisions.
///
/// This implements the error classification defined in M9:
/// - Credential errors (switch account): 401, 403, 429
/// - Transient errors (backoff + retry same credential): selected 5xx/overload statuses
/// - Permanent errors (propagate to caller): 4xx except 401/403/429
pub fn classify_error(status: u16, body: &str) -> ErrorClassification {
    match status {
        // Credential-level errors - switch to alternate credential
        401 => ErrorClassification::CredentialError,
        403 => {
            // 403 can be account-level or request-level.
            // Check for common account-level messages.
            let lower_body = body.to_lowercase();
            if lower_body.contains("quota")
                || lower_body.contains("suspended")
                || lower_body.contains("disabled")
                || lower_body.contains("billing")
                || lower_body.contains("subscription")
            {
                ErrorClassification::CredentialError
            } else {
                ErrorClassification::PermanentError
            }
        }
        429 => {
            // 429 - check if it's a quota exhaustion or temporary rate limit
            let lower_body = body.to_lowercase();
            if lower_body.contains("quota")
                || lower_body.contains("limit exceeded")
                || lower_body.contains("requests per day")
            {
                ErrorClassification::CredentialError
            } else {
                // Temporary rate limit - could retry with backoff
                // But for M9 we treat all 429s as credential errors to enable switching
                ErrorClassification::CredentialError
            }
        }
        // Transient server errors - retry with same credential.
        // 505 appears in the third-party fault probes, and 529 is used by
        // Anthropic-compatible stacks for overload.
        500 | 502 | 503 | 504 | 505 | 529 => ErrorClassification::TransientError,
        // All other errors are permanent
        _ => ErrorClassification::PermanentError,
    }
}

/// Event emitted when credentials are switched during a request.
#[derive(Debug, Clone)]
pub struct CredentialSwitchEvent {
    /// Provider name
    pub provider: String,
    /// Account switched from
    pub from_account: String,
    /// Account switched to
    pub to_account: String,
    /// Trigger error code (401, 403, 429)
    pub trigger_status: u16,
    /// Session credential switch count after this switch
    pub session_switch_count: u32,
}

impl std::fmt::Display for CredentialSwitchEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Switched credentials for {}: {} -> {} (triggered by HTTP {}, session switches: {})",
            self.provider,
            self.from_account,
            self.to_account,
            self.trigger_status,
            self.session_switch_count
        )
    }
}

/// Get the next available credential set for a provider.
///
/// Returns the credential headers and account name if an alternate is available,
/// or None if all credentials are exhausted.
pub fn get_next_credential(
    session_config: &SessionConfig,
    provider_name: &str,
) -> Option<(HashMap<String, String>, String)> {
    let state = session_config.credential_state.get(provider_name)?;

    if state.exhausted {
        return None;
    }

    let alternates = session_config.alternate_credentials.get(provider_name)?;

    // Current index 0 means we're on primary credentials
    // Index 1+ means we're on alternates[index-1]
    let next_index = state.current_index + 1;

    if next_index > alternates.len() {
        // All credentials exhausted
        return None;
    }

    // Get the next alternate credential that has not already failed.
    let cred = alternates.iter().skip(next_index.saturating_sub(1)).find(|credential| {
        !state.failed_credential_ids.contains(&credential_attempt_id(
            &credential.account_name,
            &credential.headers,
        ))
    })?;
    Some((cred.headers.clone(), cred.account_name.clone()))
}

/// Check if there are more credentials available for a provider.
pub fn has_more_credentials(session_config: &SessionConfig, provider_name: &str) -> bool {
    let state = match session_config.credential_state.get(provider_name) {
        Some(s) => s,
        None => return false,
    };

    if state.exhausted {
        return false;
    }

    let alternates = match session_config.alternate_credentials.get(provider_name) {
        Some(a) => a,
        None => return false,
    };

    alternates.iter().skip(state.current_index).any(|credential| {
        !state.failed_credential_ids.contains(&credential_attempt_id(
            &credential.account_name,
            &credential.headers,
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ProxyConfig;
    use std::sync::atomic::AtomicU32;

    /// A WebSocket handshake's headers on an HTTP request made from them
    /// (HD-AREQ6, the MITM's probe of a Responses WebSocket turn): the
    /// handshake's and the connection's own go, and so does the Responses
    /// WebSocket's beta, while every other beta and header stays.
    #[test]
    fn an_http_request_from_a_websocket_handshake_drops_its_handshake_headers() {
        for (name, value) in [
            ("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ=="),
            ("sec-websocket-version", "13"),
            ("Upgrade", "websocket"),
            ("connection", "Upgrade"),
            ("host", "api.openai.com"),
            ("OpenAI-Beta", "responses_websockets=2026-02-06"),
            ("openai-beta", "responses_websockets_v2"),
        ] {
            assert_eq!(
                http_header_from_websocket_handshake(name, value),
                None,
                "{name}: {value}"
            );
        }
        assert_eq!(
            http_header_from_websocket_handshake(
                "openai-beta",
                "responses_websockets=2026-02-06, assistants=v2"
            )
            .as_deref(),
            Some("assistants=v2"),
            "another beta stays"
        );
        for (name, value) in [
            ("authorization", "Bearer token"),
            ("chatgpt-account-id", "account"),
            ("originator", "codex_cli_rs"),
            ("x-codex-turn-metadata", "{}"),
        ] {
            assert_eq!(
                http_header_from_websocket_handshake(name, value).as_deref(),
                Some(value),
                "{name} stays"
            );
        }
    }

    // =========================================================================
    // M9 Verification: Error Classification Tests
    // =========================================================================

    #[tokio::test]
    async fn scenario_models_include_grok_models_for_grok_agent() {
        let mut config = ProxyConfig::default();
        config.scenario.enabled = true;
        config.scenario.agent_type = Some("grok".to_string());
        let proxy = LlmApiProxy::new(config).await.expect("proxy");

        let response = proxy.list_models_scenario().await.expect("models");
        let data = response.payload["data"].as_array().expect("data array");
        let ids: Vec<_> = data.iter().filter_map(|model| model["id"].as_str()).collect();

        assert_eq!(
            ids,
            vec![ah_domain_types::model_defaults::provider_model("xai")]
        );
    }

    /// `--catalog-model`: the catalog lists each extra model once after the
    /// default one, and for a Copilot CLI client each entry carries a Copilot
    /// catalog entry's chat capability and enabled policy (SAC-M8: Copilot
    /// CLI ran another model when its catalog lacked the configured one).
    #[tokio::test]
    async fn scenario_models_list_the_catalog_models_in_copilot_shape() {
        let mut config = ProxyConfig::default();
        config.scenario.enabled = true;
        config.scenario.agent_type = Some("copilot".to_string());
        config.scenario.catalog_models = vec![
            "claude-haiku-4.5".to_string(),
            "claude-haiku-4.5".to_string(),
        ];
        let proxy = LlmApiProxy::new(config).await.expect("proxy");
        let response = proxy.list_models_scenario().await.expect("models");
        let data = response.payload["data"].as_array().expect("data array");
        let ids: Vec<_> = data.iter().filter_map(|model| model["id"].as_str()).collect();
        assert_eq!(ids.len(), 2, "{ids:?}");
        assert_eq!(ids[1], "claude-haiku-4.5");
        for model in data {
            assert_eq!(model["capabilities"]["type"], "chat");
            assert_eq!(model["policy"]["state"], "enabled");
            assert_eq!(model["model_picker_enabled"], true);
        }

        let mut config = ProxyConfig::default();
        config.scenario.enabled = true;
        config.scenario.agent_type = Some("codex".to_string());
        config.scenario.catalog_models = vec!["gpt-6-luna".to_string()];
        let proxy = LlmApiProxy::new(config).await.expect("proxy");
        let response = proxy.list_models_scenario().await.expect("models");
        let data = response.payload["data"].as_array().expect("data array");
        assert_eq!(data.last().unwrap()["slug"], "gpt-6-luna");
        assert!(data.iter().all(|model| model.get("capabilities").is_none()));
    }

    /// AL9 verification: a 429 that names no reset time falls back to the
    /// account limits store of the session's daemon database, and takes the
    /// reset of the window that is spent: with `rolling_5h` limited (reset in
    /// 20 m) and `weekly` ok (reset in 5 d), the wait-out sees 20 m. The
    /// fallback needs only the database, not a recorder, so a session whose
    /// launch resolved no device id (or has no daemon session row) keeps it.
    /// The store is a real SQLite daemon database written through the store's
    /// own API; the session is a real prepared proxy session.
    #[tokio::test]
    async fn test_cached_reset_fallback_uses_the_exhausted_window() {
        use crate::account_limits::{AccountLimitRecorder, DaemonDatabaseSink};
        use ah_credentials::account_limits::{LimitSource, WindowKind, rate_limit_observation};
        use ah_credentials::{RateLimitInfo, UpstreamFault, classify_upstream_fault};

        let temp = tempfile::tempdir().expect("tempdir");
        let database_path = temp.path().join("daemon.sqlite");
        let now_ms = crate::rate_limit_wait::unix_now_ms();
        let at = |offset_ms: u64| {
            chrono::DateTime::<chrono::Utc>::from_timestamp_millis((now_ms + offset_ms) as i64)
        };
        let account = ah_credentials::Account::new("work-a".to_string(), AgentSoftware::Claude);
        let observed_at = at(0).expect("now");
        let five_hour_spent = RateLimitInfo {
            requests_used: Some(50),
            requests_limit: Some(50),
            requests_remaining: Some(0),
            reset_at: at(20 * 60_000),
            window_seconds: Some(18_000),
            observed_at,
            ..RateLimitInfo::default()
        };
        let weekly_ok = RateLimitInfo {
            requests_used: Some(40),
            requests_limit: Some(100),
            requests_remaining: Some(60),
            reset_at: at(5 * 24 * 3_600_000),
            window_seconds: Some(604_800),
            observed_at,
            ..RateLimitInfo::default()
        };
        {
            let database = ah_local_db::Database::open_sqlite_path(
                &database_path,
                &ah_local_db::PoolConfig::default(),
            )
            .await
            .expect("daemon database");
            let store = ah_local_db::AccountLimitStore::new(database.pool());
            for (kind, reading) in [
                (WindowKind::Rolling5h, &five_hour_spent),
                (WindowKind::Weekly, &weekly_ok),
            ] {
                let observation = rate_limit_observation(
                    &account,
                    kind,
                    "",
                    reading,
                    LimitSource::ProxyHeader,
                    "dev-al9-proxy",
                );
                store
                    .record_observation(
                        ah_local_db::DEFAULT_TENANT_ID,
                        &observation,
                        None,
                        now_ms as i64,
                    )
                    .await
                    .expect("record a window");
            }
            database.close().await;
        }

        let (proxy, api_key) = proxy_with_switching_session_for_provider(
            "http://127.0.0.1:9".to_string(),
            "anthropic".to_string(),
            AuthMode::OAuthSubscription,
        )
        .await;
        // Without a store the session has no fallback.
        assert_eq!(
            proxy.cached_rate_limits(&api_key, "work-a", "anthropic", now_ms).await,
            None
        );
        // The binding a launch without a daemon session row sends: the daemon
        // database, but no session and no device id. Nothing is recorded (no
        // recorder), yet the fallback reads the store.
        proxy
            .configure_session_rate_limits(
                &api_key,
                &RateLimitWaitSettings {
                    wait_out_session_limit_up_to_secs: Some(15 * 60),
                    agent: Some(AgentSoftware::Claude),
                },
                Some(SessionAccountBinding {
                    database: Some(database_path.clone()),
                    associated_account: Some("work-a".to_string()),
                    provider: Some("anthropic".to_string()),
                    ..SessionAccountBinding::default()
                }),
            )
            .await
            .expect("configure the session");
        assert!(
            proxy.limit_recorders.read().await.get(&api_key).is_none(),
            "no device id, so nothing is recorded"
        );

        let cached = proxy
            .cached_rate_limits(&api_key, "work-a", "anthropic", now_ms)
            .await
            .expect("the spent 5-hour window");
        assert_eq!(cached.reset_at, five_hour_spent.reset_at);
        assert_eq!(cached.window_seconds, Some(18_000));

        // A bare 429 (no reset header, no body reset, no Retry-After).
        let fault = classify_upstream_fault(429, &HashMap::new(), "{}", now_ms, Some(&cached));
        let UpstreamFault::TimeBoundedLimit(reset) = fault else {
            panic!("expected a time-bounded limit, got {fault:?}");
        };
        assert_eq!(reset.reset_at_ms, now_ms + 20 * 60_000);
        assert_eq!(reset.source, ah_credentials::ResetSource::CachedTelemetry);

        // Another account's windows are not this account's.
        assert_eq!(
            proxy.cached_rate_limits(&api_key, "work-b", "anthropic", now_ms).await,
            None
        );
        // Once the 5-hour reset has passed, nothing is held any more: the ok
        // weekly window's far reset is never taken for the spent window's.
        assert_eq!(
            proxy
                .cached_rate_limits(&api_key, "work-a", "anthropic", now_ms + 21 * 60_000)
                .await,
            None
        );

        // A session that also records (device id resolved) reads the same
        // store through the same reader.
        proxy
            .install_account_limit_recorder(
                &api_key,
                Some(AccountLimitRecorder::new(
                    Arc::new(DaemonDatabaseSink::new(
                        database_path,
                        ah_local_db::DEFAULT_TENANT_ID.to_string(),
                    )),
                    AgentSoftware::Claude,
                    "dev-al9-proxy".to_string(),
                )),
            )
            .await;
        assert_eq!(
            proxy
                .cached_rate_limits(&api_key, "work-a", "anthropic", now_ms)
                .await
                .and_then(|cached| cached.reset_at),
            five_hour_spent.reset_at
        );
        // Ending the session drops its reader.
        proxy.end_session(&api_key).await.expect("end the session");
        assert_eq!(
            proxy.cached_rate_limits(&api_key, "work-a", "anthropic", now_ms).await,
            None
        );
    }

    /// RAR5 verification: the wait-out decision over real 5h / 7d limit
    /// headers. A session or weekly limit is waited out exactly when its reset
    /// is at most `wait-out-session-limit-up-to` away (or no permitted
    /// alternate exists), whichever window is exhausted; 401/403 and `N = 0`
    /// switch at once.
    #[test]
    fn test_wait_out_session_limit_5h_vs_7d_and_no_alternate_decision() {
        use crate::rate_limit_wait::{RateLimitWaitPolicy, client_hold_limit};
        use ah_credentials::{UpstreamFault, classify_upstream_fault};
        use ah_domain_types::{AccountLineageReason, RateLimitWaitMode};

        // 2025-10-09T08:53:20Z, a whole second.
        const NOW_MS: u64 = 1_760_000_000_000;
        const MINUTE: u64 = 60;
        let at = |offset_secs: u64| (NOW_MS / 1000 + offset_secs).to_string();
        let headers = |pairs: &[(&str, String)]| -> HashMap<String, String> {
            pairs.iter().map(|(name, value)| (name.to_string(), value.clone())).collect()
        };
        // Anthropic unified limit headers: `<window>-status` / `<window>-reset`.
        let anthropic = |five_hour: (&str, u64), seven_day: (&str, u64)| {
            classify_upstream_fault(
                429,
                &headers(&[
                    (
                        "anthropic-ratelimit-unified-5h-status",
                        five_hour.0.to_string(),
                    ),
                    ("anthropic-ratelimit-unified-5h-reset", at(five_hour.1)),
                    (
                        "anthropic-ratelimit-unified-7d-status",
                        seven_day.0.to_string(),
                    ),
                    ("anthropic-ratelimit-unified-7d-reset", at(seven_day.1)),
                ]),
                r#"{"type":"error","error":{"type":"rate_limit_error","message":"rate limited"}}"#,
                NOW_MS,
                None,
            )
        };
        // Codex primary (5h) / secondary (7d) windows.
        let codex = |primary: (&str, u64), secondary: (&str, u64)| {
            classify_upstream_fault(
                429,
                &headers(&[
                    ("x-codex-primary-used-percent", primary.0.to_string()),
                    ("x-codex-primary-reset-after-seconds", primary.1.to_string()),
                    ("x-codex-secondary-used-percent", secondary.0.to_string()),
                    (
                        "x-codex-secondary-reset-after-seconds",
                        secondary.1.to_string(),
                    ),
                ]),
                r#"{"error":{"type":"usage_limit_reached","message":"usage limit"}}"#,
                NOW_MS,
                None,
            )
        };
        // N = 15m; Codex's measured hold limit (it survives a 900 s hold), so
        // waits up to 15m are held in flight and longer ones park.
        let policy = RateLimitWaitPolicy {
            wait_out_up_to: Duration::from_secs(15 * MINUTE),
            client_hold_limit: client_hold_limit(AgentSoftware::Codex),
        };
        assert_eq!(policy.client_hold_limit, Duration::from_secs(900));
        let wait_out =
            |secs: u64, mode: RateLimitWaitMode, cause: WaitOutCause| RateLimitDecision::WaitOut {
                wait: Duration::from_secs(secs),
                reset_at_ms: NOW_MS + secs * 1000,
                mode,
                cause,
            };
        let switch = |reason: AccountLineageReason| RateLimitDecision::SwitchAccount { reason };
        const WITH_ALTERNATE: bool = true;
        const NO_ALTERNATE: bool = false;

        // (a) 5h limit rejected, reset in 8m (the allowed 7d window resets in
        // 3 days and must not be read): wait out 8m on the same account.
        let five_hour_8m = anthropic(("rejected", 8 * MINUTE), ("allowed", 3 * 86_400));
        assert_eq!(
            decide_rate_limit_action(&five_hour_8m, NOW_MS, &policy, WITH_ALTERNATE),
            wait_out(
                8 * MINUTE,
                RateLimitWaitMode::HoldInFlight,
                WaitOutCause::WithinThreshold
            )
        );
        assert_eq!(
            decide_rate_limit_action(
                &codex(("100", 8 * MINUTE), ("41", 3 * 86_400)),
                NOW_MS,
                &policy,
                WITH_ALTERNATE
            ),
            wait_out(
                8 * MINUTE,
                RateLimitWaitMode::HoldInFlight,
                WaitOutCause::WithinThreshold
            )
        );
        // The same 8m wait outlasts Claude Code's measured client timeout, so
        // for a Claude session it parks instead of holding.
        let claude_policy = RateLimitWaitPolicy {
            client_hold_limit: client_hold_limit(AgentSoftware::Claude),
            ..policy
        };
        assert_eq!(
            decide_rate_limit_action(&five_hour_8m, NOW_MS, &claude_policy, WITH_ALTERNATE),
            wait_out(
                8 * MINUTE,
                RateLimitWaitMode::ParkDormant,
                WaitOutCause::WithinThreshold
            )
        );

        // (b) 7d weekly limit rejected, reset in 10m: waited out exactly like a
        // session limit (the 5h window is allowed and resets later).
        assert_eq!(
            decide_rate_limit_action(
                &anthropic(("allowed", 4 * 3600), ("rejected", 10 * MINUTE)),
                NOW_MS,
                &policy,
                WITH_ALTERNATE
            ),
            wait_out(
                10 * MINUTE,
                RateLimitWaitMode::HoldInFlight,
                WaitOutCause::WithinThreshold
            )
        );
        assert_eq!(
            decide_rate_limit_action(
                &codex(("12", 4 * 3600), ("100", 10 * MINUTE)),
                NOW_MS,
                &policy,
                WITH_ALTERNATE
            ),
            wait_out(
                10 * MINUTE,
                RateLimitWaitMode::HoldInFlight,
                WaitOutCause::WithinThreshold
            )
        );

        // (c) 5h reset in 42m, or 7d reset in 3d, with a permitted alternate:
        // switch now.
        let five_hour_42m = anthropic(("rejected", 42 * MINUTE), ("allowed", 3 * 86_400));
        let seven_day_3d = anthropic(("allowed", 3600), ("rejected", 3 * 86_400));
        for fault in [&five_hour_42m, &seven_day_3d] {
            assert_eq!(
                decide_rate_limit_action(fault, NOW_MS, &policy, WITH_ALTERNATE),
                switch(AccountLineageReason::RateLimit)
            );
        }
        assert_eq!(
            decide_rate_limit_action(
                &codex(("100", 42 * MINUTE), ("50", 3 * 86_400)),
                NOW_MS,
                &policy,
                WITH_ALTERNATE
            ),
            switch(AccountLineageReason::RateLimit)
        );

        // (d) reset in 42m but no alternate the session's policy permits: wait
        // (parked Dormant until the reset) on the same account rather than
        // failing or leaking to a forbidden one.
        assert_eq!(
            decide_rate_limit_action(&five_hour_42m, NOW_MS, &policy, NO_ALTERNATE),
            wait_out(
                42 * MINUTE,
                RateLimitWaitMode::ParkDormant,
                WaitOutCause::NoPermittedAlternate
            )
        );

        // (e) 401/403 authentication failures have no reset: switch at once.
        let unauthorized = classify_upstream_fault(
            401,
            &HashMap::new(),
            r#"{"error":{"message":"invalid x-api-key"}}"#,
            NOW_MS,
            None,
        );
        assert_eq!(unauthorized, UpstreamFault::AuthFailure { status: 401 });
        assert_eq!(
            decide_rate_limit_action(&unauthorized, NOW_MS, &policy, WITH_ALTERNATE),
            switch(AccountLineageReason::AuthFailure)
        );
        let suspended = classify_upstream_fault(
            403,
            &HashMap::new(),
            r#"{"error":{"message":"This account has been suspended"}}"#,
            NOW_MS,
            None,
        );
        assert_eq!(
            decide_rate_limit_action(&suspended, NOW_MS, &policy, WITH_ALTERNATE),
            switch(AccountLineageReason::AuthFailure)
        );

        // (f) N = 0 switches immediately, even for an 8m reset.
        let switch_always = RateLimitWaitPolicy {
            wait_out_up_to: Duration::ZERO,
            ..policy
        };
        assert_eq!(
            decide_rate_limit_action(&five_hour_8m, NOW_MS, &switch_always, WITH_ALTERNATE),
            switch(AccountLineageReason::RateLimit)
        );

        // Boundary: a reset exactly 15m00s away is waited out, 15m01s away
        // switches — for a 5h and for a 7d limit alike.
        for (exactly, one_second_more) in [
            (
                anthropic(("rejected", 15 * MINUTE), ("allowed", 3 * 86_400)),
                anthropic(("rejected", 15 * MINUTE + 1), ("allowed", 3 * 86_400)),
            ),
            (
                anthropic(("allowed", 3600), ("rejected", 15 * MINUTE)),
                anthropic(("allowed", 3600), ("rejected", 15 * MINUTE + 1)),
            ),
            (
                codex(("100", 15 * MINUTE), ("10", 3 * 86_400)),
                codex(("100", 15 * MINUTE + 1), ("10", 3 * 86_400)),
            ),
            (
                codex(("10", 3600), ("100", 15 * MINUTE)),
                codex(("10", 3600), ("100", 15 * MINUTE + 1)),
            ),
        ] {
            assert_eq!(
                decide_rate_limit_action(&exactly, NOW_MS, &policy, WITH_ALTERNATE),
                wait_out(
                    15 * MINUTE,
                    RateLimitWaitMode::HoldInFlight,
                    WaitOutCause::WithinThreshold
                )
            );
            assert_eq!(
                decide_rate_limit_action(&one_second_more, NOW_MS, &policy, WITH_ALTERNATE),
                switch(AccountLineageReason::RateLimit)
            );
        }
    }

    /// RAR5: a runtime switch replaces every account-bound header (RAR1's
    /// set) — a Codex subscription's `chatgpt-account-id` never outlives the
    /// account it belongs to — and keeps the rest.
    #[test]
    fn test_credential_switch_rewrites_every_account_bound_header() {
        let current = HashMap::from([
            ("authorization".to_string(), "Bearer account-a".to_string()),
            ("chatgpt-account-id".to_string(), "acct-a".to_string()),
            ("OpenAI-Organization".to_string(), "org-a".to_string()),
            ("x-request-source".to_string(), "agent-harbor".to_string()),
        ]);
        let next = CredentialSet {
            account_name: "account-b".to_string(),
            headers: HashMap::from([("authorization".to_string(), "Bearer account-b".to_string())]),
            priority: 1,
        };
        assert_eq!(
            headers_with_credential(&current, &next),
            HashMap::from([
                ("authorization".to_string(), "Bearer account-b".to_string()),
                ("x-request-source".to_string(), "agent-harbor".to_string()),
            ])
        );
    }

    /// Test: 401 is classified as credential error.
    #[test]
    fn test_classify_401_as_credential_error() {
        let classification = classify_error(401, "Unauthorized");
        assert_eq!(classification, ErrorClassification::CredentialError);
    }

    /// Test: 403 with quota message is classified as credential error.
    #[test]
    fn test_classify_403_quota_as_credential_error() {
        let classification = classify_error(403, "You have exceeded your quota");
        assert_eq!(classification, ErrorClassification::CredentialError);

        let classification = classify_error(403, "Account suspended");
        assert_eq!(classification, ErrorClassification::CredentialError);

        let classification = classify_error(403, "Billing issue detected");
        assert_eq!(classification, ErrorClassification::CredentialError);
    }

    /// Test: 403 without quota message is classified as permanent error.
    #[test]
    fn test_classify_403_permission_as_permanent() {
        let classification = classify_error(403, "You do not have access to this resource");
        assert_eq!(classification, ErrorClassification::PermanentError);
    }

    /// Test: 429 is classified as credential error.
    #[test]
    fn test_classify_429_as_credential_error() {
        let classification = classify_error(429, "Rate limit exceeded");
        assert_eq!(classification, ErrorClassification::CredentialError);

        let classification = classify_error(429, "Too many requests");
        assert_eq!(classification, ErrorClassification::CredentialError);
    }

    /// Test: 5xx errors are classified as transient.
    #[test]
    fn test_classify_5xx_as_transient() {
        assert_eq!(
            classify_error(500, "Internal server error"),
            ErrorClassification::TransientError
        );
        assert_eq!(
            classify_error(502, "Bad gateway"),
            ErrorClassification::TransientError
        );
        assert_eq!(
            classify_error(503, "Service unavailable"),
            ErrorClassification::TransientError
        );
        assert_eq!(
            classify_error(504, "Gateway timeout"),
            ErrorClassification::TransientError
        );
        assert_eq!(
            classify_error(505, "HTTP version not supported"),
            ErrorClassification::TransientError
        );
        assert_eq!(
            classify_error(529, "overloaded"),
            ErrorClassification::TransientError
        );
    }

    /// Test: 400 is classified as permanent error.
    #[test]
    fn test_classify_400_as_permanent() {
        let classification = classify_error(400, "Bad request: invalid model");
        assert_eq!(classification, ErrorClassification::PermanentError);
    }

    // =========================================================================
    // Overload retry classification tests
    // =========================================================================

    /// 529 with `Retry-After` should be honored verbatim. Anthropic-style
    /// overload — pure fleet capacity throttle.
    #[test]
    fn test_overload_retry_529_with_header() {
        let wait = overload_retry_wait(529, "", Some(Duration::from_secs(45)));
        assert_eq!(wait, Some(Duration::from_secs(45)));
    }

    /// 529 without `Retry-After` falls back to the fixed wait.
    #[test]
    fn test_overload_retry_529_without_header() {
        let wait = overload_retry_wait(529, "", None);
        assert_eq!(wait, Some(OVERLOAD_FIXED_WAIT_NO_HEADER));
    }

    /// 503 only triggers overload retry when `Retry-After` is present —
    /// otherwise we fall through to existing TransientError handling.
    #[test]
    fn test_overload_retry_503_with_header() {
        assert_eq!(
            overload_retry_wait(503, "Service unavailable", Some(Duration::from_secs(10))),
            Some(Duration::from_secs(10))
        );
        assert_eq!(
            overload_retry_wait(503, "Service unavailable", None),
            None,
            "503 without Retry-After should fall through to existing transient handling"
        );
    }

    /// Session-Analytics M7 D2: what a held answer was. Capacity answers
    /// (`529`, `503`, a body naming an overload, `server_is_overloaded`) are
    /// overloads; a `429` naming none is a rate limit.
    #[test]
    fn hold_reason_tells_an_overload_from_a_rate_limit() {
        use crate::overload::hold_reason;
        use ah_rest_api_contract::ProxyHoldReason::{Overload, RateLimit};
        assert_eq!(hold_reason(529, ""), Overload);
        assert_eq!(hold_reason(503, "Service unavailable"), Overload);
        assert_eq!(
            hold_reason(503, r#"{"error":{"code":"server_is_overloaded"}}"#),
            Overload
        );
        assert_eq!(
            hold_reason(429, r#"{"error":{"type":"overloaded_error"}}"#),
            Overload
        );
        assert_eq!(
            hold_reason(429, "API Error: Server is temporarily limiting requests"),
            Overload
        );
        assert_eq!(hold_reason(429, "Too many requests"), RateLimit);
        assert_eq!(
            hold_reason(429, r#"{"error":{"type":"rate_limit_error"}}"#),
            RateLimit
        );
    }

    /// 429 with `Retry-After` is a fleet capacity throttle (per-account
    /// quotas typically respond with a JSON body that we detect separately).
    #[test]
    fn test_overload_retry_429_with_header() {
        let wait = overload_retry_wait(429, "Too many requests", Some(Duration::from_secs(60)));
        assert_eq!(wait, Some(Duration::from_secs(60)));
    }

    /// 429 with the Anthropic capacity-overload body signature triggers the
    /// fixed wait even when `Retry-After` is absent. This is the exact
    /// failure mode that caused "Please resume work" prompts in production.
    #[test]
    fn test_overload_retry_429_anthropic_overload_signature() {
        let body = "API Error: Server is temporarily limiting requests \
                    (not your usage limit) · Rate limited";
        let wait = overload_retry_wait(429, body, None);
        assert_eq!(wait, Some(OVERLOAD_FIXED_WAIT_NO_HEADER));
    }

    /// 429 indicating a per-account quota exhaustion is NOT an overload —
    /// must fall through to credential switching.
    #[test]
    fn test_overload_retry_429_quota_falls_through() {
        assert_eq!(
            overload_retry_wait(429, "You have exceeded your quota for today", None),
            None
        );
        assert_eq!(
            overload_retry_wait(429, "Rate limit exceeded: requests per day", None),
            None
        );
        assert_eq!(
            overload_retry_wait(429, "Token usage limit exceeded", None),
            None
        );
    }

    /// Generic 429 with neither header nor matching signature does not
    /// trigger an overload retry — falls through to existing behavior.
    #[test]
    fn test_overload_retry_429_generic_no_retry() {
        assert_eq!(overload_retry_wait(429, "Too many requests", None), None);
    }

    /// Non-overload status codes never trigger the overload retry path.
    #[test]
    fn test_overload_retry_other_statuses_ignored() {
        for status in [200, 400, 401, 403, 404, 500, 502, 504] {
            assert_eq!(
                overload_retry_wait(status, "Server is temporarily limiting requests", None),
                None,
                "status {} should not trigger overload retry",
                status
            );
        }
    }

    /// `Retry-After` parsing handles integer-seconds format.
    #[test]
    fn test_retry_after_from_headers_integer_seconds() {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            "retry-after",
            reqwest::header::HeaderValue::from_static("42"),
        );
        assert_eq!(
            retry_after_from_headers(&headers),
            Some(Duration::from_secs(42))
        );
    }

    /// `Retry-After` parsing returns None for non-numeric values (we don't
    /// support the HTTP-date form).
    #[test]
    fn test_retry_after_from_headers_non_numeric() {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            "retry-after",
            reqwest::header::HeaderValue::from_static("Tue, 03 Jun 2026 12:00:00 GMT"),
        );
        assert_eq!(retry_after_from_headers(&headers), None);
    }

    /// `Retry-After` parsing returns None when the header is absent.
    #[test]
    fn test_retry_after_from_headers_absent() {
        let headers = reqwest::header::HeaderMap::new();
        assert_eq!(retry_after_from_headers(&headers), None);
    }

    // =========================================================================
    // M9 Verification: Credential Set Tests
    // =========================================================================

    fn idle_test_provider() -> ProviderDefinition {
        ProviderDefinition {
            name: "anthropic".to_string(),
            base_url: "http://127.0.0.1:9".to_string(),
            headers: HashMap::from([(
                "authorization".to_string(),
                "Bearer invented-provider-credential".to_string(),
            )]),
            auth_mode: AuthMode::default(),
            cloaking: false,
            browser_backend: None,
        }
    }

    /// A session unused past the idle timeout expires on its next lookup,
    /// by its own idle clock: one in use beside it, prepared alike, stays.
    #[tokio::test]
    async fn an_idle_session_expires_on_lookup_and_one_in_use_does_not() {
        let manager = SessionManager::with_idle_timeout(Duration::from_millis(200));
        for key in ["busy-session-key", "idle-session-key"] {
            manager
                .prepare_session(
                    key.to_string(),
                    vec![idle_test_provider()],
                    vec![],
                    "anthropic".to_string(),
                )
                .await
                .expect("prepare");
        }
        for _ in 0..8 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert!(manager.get_session_config("busy-session-key").await.is_some());
        }
        assert!(
            manager.get_session_config("idle-session-key").await.is_none(),
            "the idle session expired"
        );
        assert_eq!(manager.session_count().await, 1, "and was removed");
        assert!(manager.get_session_config("busy-session-key").await.is_some());
        manager.end_session("busy-session-key").await.expect("end");
        assert_eq!(manager.session_count().await, 0, "and an end removes one");
    }

    /// An `anthropic` provider at one fixed address with `credential`.
    fn provider_with(
        credential: &str,
        dynamic_credential_source: Option<DynamicCredentialSource>,
    ) -> ExtendedProviderDefinition {
        ExtendedProviderDefinition {
            provider: ProviderDefinition {
                headers: HashMap::from([(
                    "authorization".to_string(),
                    format!("Bearer {credential}"),
                )]),
                ..idle_test_provider()
            },
            alternate_credentials: vec![],
            dynamic_credential_source,
        }
    }

    async fn prepare_with(
        manager: &SessionManager,
        key: &str,
        provider: ExtendedProviderDefinition,
        auto_switch: bool,
    ) -> String {
        manager
            .prepare_session_extended(
                key.to_string(),
                vec![provider],
                vec![],
                "anthropic".to_string(),
                auto_switch,
            )
            .await
            .expect("prepare")
    }

    /// The `authorization` header the session's next request carries.
    async fn credential_of(manager: &SessionManager, key: &str) -> String {
        let config = manager.get_session_config(key).await.expect("a live session");
        config.providers["anthropic"].headers["authorization"].clone()
    }

    /// Two sessions at one provider address each send their own credential,
    /// also once the other has ended.
    #[tokio::test]
    async fn sessions_at_one_provider_send_their_own_credential() {
        let manager = SessionManager::new();
        for name in ["first", "second"] {
            prepare_with(&manager, name, provider_with(name, None), false).await;
        }
        for name in ["first", "second"] {
            assert_eq!(
                credential_of(&manager, name).await,
                format!("Bearer {name}"),
                "the {name} session sends its own credential"
            );
        }
        manager.end_session("first").await.expect("end");
        assert_eq!(credential_of(&manager, "second").await, "Bearer second");
    }

    /// Two sessions at one provider address each keep their own account
    /// binding and limit policy, whichever was configured last.
    #[tokio::test]
    async fn sessions_at_one_provider_keep_their_own_binding_and_policy() {
        let manager = SessionManager::new();
        let sessions = [("first", 60), ("second", 120)];
        for (name, wait) in sessions {
            prepare_with(&manager, name, provider_with(name, None), false).await;
            let policy = RateLimitWaitPolicy {
                wait_out_up_to: Duration::from_secs(wait),
                ..RateLimitWaitPolicy::default()
            };
            let binding = SessionAccountBinding {
                associated_account: Some(format!("account-of-{name}")),
                ..SessionAccountBinding::default()
            };
            assert!(manager.configure_rate_limit_handling(name, policy, Some(binding)).await);
        }
        for (name, wait) in sessions {
            let (policy, binding) = manager.rate_limit_handling(name).await.expect("configured");
            assert_eq!(
                policy.wait_out_up_to,
                Duration::from_secs(wait),
                "the {name} session keeps its limit policy"
            );
            assert_eq!(
                binding.and_then(|binding| binding.associated_account),
                Some(format!("account-of-{name}")),
                "the {name} session keeps its account binding"
            );
        }
    }

    /// A key prepared again uses the credential and the credential source given
    /// last, whether or not its session may switch or reload credentials.
    #[tokio::test]
    async fn a_key_prepared_again_uses_its_new_credential() {
        let source = |account: &str| DynamicCredentialSource {
            agent: AgentSoftware::Claude,
            primary_account_name: account.to_string(),
            provider_name: "anthropic".to_string(),
            auth_mode: AuthMode::default(),
            credentials_storage_path: PathBuf::from("/nonexistent"),
            primary_credential_path: None,
            permitted_accounts: None,
            preferred_accounts: Vec::new(),
        };
        for (case, auto_switch, dynamic) in [
            ("switching", true, false),
            ("reloading", false, true),
            ("plain", false, false),
        ] {
            let manager = SessionManager::new();
            let mut ids = Vec::new();
            for credential in ["old", "new"] {
                let source = dynamic.then(|| source(credential));
                let provider = provider_with(credential, source);
                ids.push(prepare_with(&manager, "one-key", provider, auto_switch).await);
            }
            assert_ne!(ids[0], ids[1], "each preparation is a session of its own");
            assert_eq!(
                credential_of(&manager, "one-key").await,
                "Bearer new",
                "the {case} session sends the credential prepared last"
            );
            let config = manager.get_session_config("one-key").await.expect("a live session");
            assert_eq!(
                config
                    .dynamic_credential_sources
                    .get("anthropic")
                    .map(|source| source.primary_account_name.as_str()),
                dynamic.then_some("new"),
                "the {case} session reloads from the source prepared last"
            );
        }
    }

    /// Credentials loaded for a session go to that session only, not to one
    /// its key was prepared for while they loaded.
    #[tokio::test]
    async fn reloaded_credentials_reach_only_the_session_they_were_loaded_for() {
        let manager = SessionManager::new();
        let reloaded = || {
            vec![CredentialSet {
                account_name: "reloaded".to_string(),
                headers: HashMap::new(),
                priority: 1,
            }]
        };
        let mut ids = Vec::new();
        for credential in ["old", "new"] {
            let mut source = codex_dynamic_source(PathBuf::from("/nonexistent"));
            source.provider_name = "anthropic".to_string();
            let provider = provider_with(credential, Some(source));
            ids.push(prepare_with(&manager, "one-key", provider, false).await);
        }
        for (id, installed) in [(&ids[0], None), (&ids[1], Some(1))] {
            let count = manager
                .install_reloaded_credentials("one-key", id, "anthropic", reloaded())
                .await;
            assert_eq!(count, installed, "only the live session takes them");
            let config = manager.get_session_config("one-key").await.expect("a live session");
            assert_eq!(
                config.alternate_credentials.get("anthropic").map(Vec::len),
                installed,
                "a session has only the alternates loaded for it"
            );
        }
    }

    /// Undoing a switch gives back the credential from before it, in the
    /// session the switch was made in and in no session its key was prepared
    /// for since.
    #[tokio::test]
    async fn an_undone_switch_changes_only_its_own_session() {
        let manager = SessionManager::new();
        let provider = |credential: &str| {
            let mut provider = provider_with(credential, None);
            provider.alternate_credentials = vec![CredentialSet {
                account_name: format!("{credential}-alternate"),
                headers: HashMap::from([(
                    "authorization".to_string(),
                    format!("Bearer {credential}-alternate"),
                )]),
                priority: 1,
            }];
            provider
        };
        for again in [false, true] {
            prepare_with(&manager, "one-key", provider("old"), true).await;
            let (_, _, before) = manager
                .switch_credential_reversibly("one-key", "anthropic", SameAccount::Exclude)
                .await
                .expect("an alternate");
            assert_eq!(
                credential_of(&manager, "one-key").await,
                "Bearer old-alternate"
            );
            if again {
                prepare_with(&manager, "one-key", provider("new"), true).await;
            }
            manager.undo_credential_switch("one-key", "anthropic", before).await;
            let expected = if again { "Bearer new" } else { "Bearer old" };
            assert_eq!(
                credential_of(&manager, "one-key").await,
                expected,
                "the session keeps the credential of its own preparation"
            );
            let config = manager.get_session_config("one-key").await.expect("a live session");
            assert_eq!(
                config.credential_state["anthropic"].exhausted, !again,
                "only the session of the refused switch stops switching"
            );
        }
    }

    /// Prepare `one-key` with the credential, the bound account and the ledger
    /// session `name`, and a wait-out of `wait` seconds.
    async fn prepare_configured(
        proxy: &LlmApiProxy,
        (name, wait): (&str, u64),
        org_id: Option<&str>,
    ) -> anyhow::Result<String> {
        let binding = SessionAccountBinding {
            session_id: Some(name.to_string()),
            database: Some(PathBuf::from("/nonexistent/sessions.db")),
            org_id: org_id.map(str::to_string),
            associated_account: Some(name.to_string()),
            ..SessionAccountBinding::default()
        };
        proxy
            .prepare_configured_session(
                "one-key".to_string(),
                vec![provider_with(name, None)],
                vec![],
                "anthropic".to_string(),
                false,
                SessionLimits {
                    settings: RateLimitWaitSettings {
                        wait_out_session_limit_up_to_secs: Some(wait),
                        agent: None,
                    },
                    binding: Some(binding),
                },
            )
            .await
    }

    /// Check that `one-key` has the credential, bound account, ledger and
    /// limit policy of the preparation `(name, wait)`.
    async fn assert_configured_as(proxy: &LlmApiProxy, (name, wait): (&str, u64), when: &str) {
        let manager = &proxy.session_manager;
        let (policy, binding) =
            manager.rate_limit_handling("one-key").await.expect("a live session");
        let ledger = proxy.session_ledgers.read().await.get("one-key").cloned();
        assert_eq!(
            (
                credential_of(manager, "one-key").await,
                binding.and_then(|binding| binding.associated_account).as_deref(),
                ledger.as_ref().map(|ledger| ledger.session_id()),
                policy.wait_out_up_to,
            ),
            (
                format!("Bearer {name}"),
                Some(name),
                Some(name),
                Duration::from_secs(wait)
            ),
            "{when}, the key is configured by one preparation"
        );
    }

    /// A preparation takes effect as a whole: dropped while it waits for any
    /// of its locks, it leaves the key the credential, account binding, ledger
    /// and limit policy of the preparation before it.
    #[tokio::test]
    async fn a_preparation_takes_effect_as_a_whole() {
        let (first, second) = (("first", 60), ("second", 120));
        let proxy = LlmApiProxy::new(ProxyConfig::default()).await.expect("proxy");
        prepare_configured(&proxy, first, None).await.expect("first");
        assert_configured_as(&proxy, first, "prepared").await;

        for lock in ["ledgers", "recorders", "windows", "sessions", "ended"] {
            let mut preparation = Box::pin(prepare_configured(&proxy, second, None));
            let manager = &proxy.session_manager;
            // A read guard on that lock alone keeps the preparation waiting.
            let mut held = (None, None, None, None, None);
            match lock {
                "ledgers" => held.0 = Some(proxy.session_ledgers.read().await),
                "recorders" => held.1 = Some(proxy.limit_recorders.read().await),
                "windows" => held.2 = Some(proxy.limit_windows.read().await),
                "sessions" => held.3 = Some(manager.sessions.read().await),
                _ => held.4 = Some(manager.ended.read().await),
            }
            let waited = tokio::time::timeout(Duration::from_millis(50), &mut preparation).await;
            assert!(waited.is_err(), "a preparation waits for the {lock}");
            drop(held);
            // Dropped halfway, as when its client disconnects.
            drop(preparation);
            assert_configured_as(&proxy, first, &format!("after a drop at the {lock}")).await;
        }

        prepare_configured(&proxy, second, None).await.expect("second");
        assert_configured_as(&proxy, second, "prepared again").await;
    }

    /// Requests with a key whose limits can't be opened are refused, whether
    /// or not the key had a session; preparing it again serves it.
    #[tokio::test]
    async fn a_key_prepared_without_its_limits_is_refused() {
        for had_session in [false, true] {
            let proxy = LlmApiProxy::new(ProxyConfig::default()).await.expect("proxy");
            if had_session {
                prepare_configured(&proxy, ("first", 60), None).await.expect("first");
            }
            prepare_configured(&proxy, ("second", 120), Some("not an organization"))
                .await
                .expect_err("an invalid organization");
            assert!(
                proxy.refuse_ended_session(Some("one-key")).await.is_err(),
                "a request with the key is refused (had a session: {had_session})"
            );
            assert!(proxy.session_ledgers.read().await.get("one-key").is_none());

            prepare_configured(&proxy, ("third", 180), None).await.expect("third");
            assert_configured_as(&proxy, ("third", 180), "prepared again").await;
        }
    }

    /// Preparing, looking up, ending and reaping sessions concurrently
    /// always completes: every path takes the session manager's locks in one
    /// order.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn prepare_lookup_end_and_reap_never_deadlock() {
        let manager = Arc::new(SessionManager::new());
        let mut workers = Vec::new();
        for worker in 0..8 {
            let manager = manager.clone();
            workers.push(tokio::spawn(async move {
                for round in 0..300_u32 {
                    let key = format!("stress-session-{worker}-{}", round % 4);
                    manager
                        .prepare_session(
                            key.clone(),
                            vec![idle_test_provider()],
                            vec![],
                            "anthropic".to_string(),
                        )
                        .await
                        .expect("prepare");
                    let _ = manager.get_session_config(&key).await;
                    if round % 3 == 0 {
                        manager.end_session(&key).await.expect("end");
                    }
                    if round % 5 == 0 {
                        let _ = manager.cleanup_expired_sessions().await;
                    }
                }
            }));
        }
        let finished =
            tokio::time::timeout(Duration::from_secs(60), futures::future::join_all(workers)).await;
        assert!(finished.is_ok(), "concurrent session operations deadlocked");
        for result in finished.expect("finished") {
            result.expect("a worker panicked");
        }
    }

    /// A session in constant use still ends at its maximum lifetime, and an
    /// ended or expired key is told apart from one that never named a
    /// session, until it is prepared again.
    #[tokio::test]
    async fn a_busy_session_ends_at_its_maximum_lifetime_and_its_key_stays_ended() {
        let manager =
            SessionManager::with_limits(Duration::from_secs(60), Duration::from_millis(200));
        let prepare = |key: &'static str| {
            manager.prepare_session(
                key.to_string(),
                vec![idle_test_provider()],
                vec![],
                "anthropic".to_string(),
            )
        };
        prepare("lifetime-session-key").await.expect("prepare");
        for _ in 0..8 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            let _ = manager.get_session_config("lifetime-session-key").await;
        }
        assert!(matches!(
            manager.lookup("lifetime-session-key").await,
            SessionLookup::Ended
        ));
        assert!(matches!(
            manager.lookup("never-a-session-key").await,
            SessionLookup::Unknown
        ));
        prepare("ended-session-key").await.expect("prepare");
        manager.end_session("ended-session-key").await.expect("end");
        assert!(matches!(
            manager.lookup("ended-session-key").await,
            SessionLookup::Ended
        ));
        prepare("ended-session-key").await.expect("prepare again");
        assert!(matches!(
            manager.lookup("ended-session-key").await,
            SessionLookup::Live(_)
        ));
    }

    /// The record of ended keys stays bounded however fast sessions are
    /// prepared and ended: at most 65,536 entries, the oldest given up first.
    #[tokio::test]
    async fn the_ended_key_record_stays_bounded() {
        let manager = SessionManager::new();
        for cycle in 0..(65_536 + 512) {
            let key = format!("sk-session-cycled-{cycle:032x}");
            manager
                .prepare_session(
                    key.clone(),
                    vec![idle_test_provider()],
                    vec![],
                    "anthropic".to_string(),
                )
                .await
                .expect("prepare");
            manager.end_session(&key).await.expect("end");
        }
        let held = manager.ended.read().await.len();
        assert!(held <= 65_536, "the ended-key record holds {held} entries");
        let newest = format!("sk-session-cycled-{:032x}", 65_536 + 511);
        assert!(
            matches!(manager.lookup(&newest).await, SessionLookup::Ended),
            "the most recently ended key is still recorded"
        );
    }

    /// The reaper removes an idle session nobody looks up again.
    #[tokio::test]
    async fn the_reaper_removes_idle_sessions_unasked() {
        let manager = Arc::new(SessionManager::with_idle_timeout(Duration::from_millis(
            100,
        )));
        manager
            .prepare_session(
                "reaped-session-key".to_string(),
                vec![idle_test_provider()],
                vec![],
                "anthropic".to_string(),
            )
            .await
            .expect("prepare");
        let reaper = manager.spawn_reaper(Duration::from_millis(50));
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(
            manager.session_count().await,
            0,
            "the idle session was reaped"
        );
        reaper.abort();
    }

    /// Test: prepare-session accepts multiple credential sets.
    ///
    /// Verifies M9 Verification Requirement 5:
    /// "Unit tests for prepare-session accepting multiple credential sets per provider."
    #[tokio::test]
    async fn test_prepare_session_with_multiple_credentials() {
        let manager = SessionManager::new();

        let primary = ProviderDefinition {
            name: "anthropic".to_string(),
            base_url: "https://api.anthropic.com".to_string(),
            headers: {
                let mut h = HashMap::new();
                h.insert(
                    "Authorization".to_string(),
                    "Bearer primary-token".to_string(),
                );
                h
            },
            auth_mode: AuthMode::default(),
            cloaking: false,
            browser_backend: None,
        };

        let alternate1 = CredentialSet {
            account_name: "work-account".to_string(),
            headers: {
                let mut h = HashMap::new();
                h.insert("Authorization".to_string(), "Bearer work-token".to_string());
                h
            },
            priority: 1,
        };

        let alternate2 = CredentialSet {
            account_name: "personal-account".to_string(),
            headers: {
                let mut h = HashMap::new();
                h.insert(
                    "Authorization".to_string(),
                    "Bearer personal-token".to_string(),
                );
                h
            },
            priority: 2,
        };

        let extended_provider = ExtendedProviderDefinition {
            provider: primary,
            alternate_credentials: vec![alternate1.clone(), alternate2.clone()],
            dynamic_credential_source: None,
        };

        let session_id = manager
            .prepare_session_extended(
                "test-api-key".to_string(),
                vec![extended_provider],
                vec![],
                "anthropic".to_string(),
                true,
            )
            .await
            .unwrap();

        assert!(session_id.starts_with("session-"));

        // Verify the session config was created with alternate credentials
        let config = manager.get_session_config("test-api-key").await.unwrap();

        assert!(config.auto_switch_enabled);
        assert!(config.alternate_credentials.contains_key("anthropic"));

        let alternates = config.alternate_credentials.get("anthropic").unwrap();
        assert_eq!(alternates.len(), 2);
        assert_eq!(alternates[0].account_name, "work-account");
        assert_eq!(alternates[1].account_name, "personal-account");
    }

    fn openai_success_payload() -> serde_json::Value {
        serde_json::json!({
            "id": "chatcmpl-test",
            "object": "chat.completion",
            "created": 0,
            "model": "gpt-4o",
            "choices": [
                {
                    "index": 0,
                    "message": {
                        "role": "assistant",
                        "content": "ok"
                    },
                    "finish_reason": "stop"
                }
            ],
            "usage": {
                "prompt_tokens": 1,
                "completion_tokens": 1,
                "total_tokens": 2
            }
        })
    }

    async fn spawn_switching_provider(
        fail_all_credentials: bool,
    ) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        use axum::http::{HeaderMap, StatusCode};
        use axum::response::IntoResponse;
        use axum::{Json, Router, routing::post};

        let seen_authorizations = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let handler_seen = seen_authorizations.clone();
        let app = Router::new().route(
            "/v1/chat/completions",
            post(move |headers: HeaderMap| {
                let handler_seen = handler_seen.clone();
                async move {
                    let authorization = headers
                        .get("authorization")
                        .and_then(|value| value.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    handler_seen.lock().unwrap().push(authorization.clone());

                    if !fail_all_credentials && authorization == "Bearer alt-token" {
                        (StatusCode::OK, Json(openai_success_payload())).into_response()
                    } else {
                        (
                            StatusCode::TOO_MANY_REQUESTS,
                            Json(serde_json::json!({
                                "error": {
                                    "message": "subscription quota limit exceeded"
                                }
                            })),
                        )
                            .into_response()
                    }
                }
            }),
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        (format!("http://{}/v1", address), seen_authorizations)
    }

    async fn spawn_switch_then_fail_provider()
    -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        use axum::http::{HeaderMap, StatusCode};
        use axum::response::IntoResponse;
        use axum::{Json, Router, routing::post};

        let seen_authorizations = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let handler_seen = seen_authorizations.clone();
        let alt_success_used = std::sync::Arc::new(AtomicU32::new(0));
        let handler_alt_success_used = alt_success_used.clone();
        let app = Router::new().route(
            "/v1/chat/completions",
            post(move |headers: HeaderMap| {
                let handler_seen = handler_seen.clone();
                let handler_alt_success_used = handler_alt_success_used.clone();
                async move {
                    let authorization = headers
                        .get("authorization")
                        .and_then(|value| value.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    handler_seen.lock().unwrap().push(authorization.clone());

                    if authorization == "Bearer alt-token"
                        && handler_alt_success_used.fetch_add(1, Ordering::SeqCst) == 0
                    {
                        (StatusCode::OK, Json(openai_success_payload())).into_response()
                    } else {
                        (
                            StatusCode::TOO_MANY_REQUESTS,
                            Json(serde_json::json!({
                                "error": {
                                    "message": "subscription quota limit exceeded"
                                }
                            })),
                        )
                            .into_response()
                    }
                }
            }),
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        (format!("http://{}/v1", address), seen_authorizations)
    }

    async fn spawn_transient_provider() -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        use axum::http::{HeaderMap, StatusCode};
        use axum::response::IntoResponse;
        use axum::{Json, Router, routing::post};

        let seen_authorizations = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let handler_seen = seen_authorizations.clone();
        let call_count = std::sync::Arc::new(AtomicU32::new(0));
        let handler_call_count = call_count.clone();
        let app = Router::new().route(
            "/v1/chat/completions",
            post(move |headers: HeaderMap| {
                let handler_seen = handler_seen.clone();
                let handler_call_count = handler_call_count.clone();
                async move {
                    let authorization = headers
                        .get("authorization")
                        .and_then(|value| value.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    handler_seen.lock().unwrap().push(authorization);

                    if handler_call_count.fetch_add(1, Ordering::SeqCst) == 0 {
                        (
                            StatusCode::HTTP_VERSION_NOT_SUPPORTED,
                            Json(serde_json::json!({
                                "error": {
                                    "message": "temporary upstream server error"
                                }
                            })),
                        )
                            .into_response()
                    } else {
                        (StatusCode::OK, Json(openai_success_payload())).into_response()
                    }
                }
            }),
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        (format!("http://{}/v1", address), seen_authorizations)
    }

    async fn proxy_with_switching_session(base_url: String) -> (LlmApiProxy, String) {
        proxy_with_switching_session_for_provider(base_url, "openai".to_string(), AuthMode::ApiKey)
            .await
    }

    async fn proxy_with_switching_session_for_provider(
        base_url: String,
        provider_name: String,
        auth_mode: AuthMode,
    ) -> (LlmApiProxy, String) {
        let proxy = LlmApiProxy::new(ProxyConfig::default()).await.unwrap();
        let session_api_key = "sk-session-switch-test".to_string();

        proxy
            .prepare_session_extended(
                session_api_key.clone(),
                vec![ExtendedProviderDefinition {
                    provider: ProviderDefinition {
                        name: provider_name.clone(),
                        base_url,
                        headers: {
                            let mut headers = HashMap::new();
                            headers.insert(
                                "authorization".to_string(),
                                "Bearer primary-token".to_string(),
                            );
                            headers
                        },
                        auth_mode,
                        cloaking: false,
                        browser_backend: None,
                    },
                    alternate_credentials: vec![CredentialSet {
                        account_name: "alt-account".to_string(),
                        headers: {
                            let mut headers = HashMap::new();
                            headers.insert(
                                "authorization".to_string(),
                                "Bearer alt-token".to_string(),
                            );
                            headers
                        },
                        priority: 1,
                    }],
                    dynamic_credential_source: None,
                }],
                vec![ModelMapping {
                    source_pattern: "gpt".to_string(),
                    provider: provider_name.clone(),
                    model: "gpt-4o".to_string(),
                }],
                provider_name,
                true,
            )
            .await
            .unwrap();

        (proxy, session_api_key)
    }

    async fn write_codex_account(
        config: &ah_credentials::CredentialsConfig,
        name: &str,
        token: &str,
    ) -> ah_credentials::Account {
        ah_credentials::storage::ensure_credentials_dirs(config).await.unwrap();
        let account = ah_credentials::Account::new(name.to_string(), AgentSoftware::Codex);
        let registry = ah_credentials::AccountRegistry::new(config.clone());
        registry.load().await.unwrap();
        registry.add_account(account.clone()).await.unwrap();
        registry.save().await.unwrap();
        ah_credentials::storage::write_account_credentials(
            config,
            &account,
            &serde_json::json!({ "OPENAI_API_KEY": token }),
            None,
            None,
        )
        .await
        .unwrap();
        account
    }

    async fn remove_codex_account(config: &ah_credentials::CredentialsConfig, name: &str) {
        let registry = ah_credentials::AccountRegistry::new(config.clone());
        registry.load().await.unwrap();
        registry
            .remove_account_by_name_and_agent(name, &AgentSoftware::Codex)
            .await
            .unwrap();
        registry.save().await.unwrap();
    }

    fn codex_dynamic_source(storage_path: PathBuf) -> DynamicCredentialSource {
        DynamicCredentialSource {
            agent: AgentSoftware::Codex,
            primary_account_name: "primary".to_string(),
            provider_name: "openai".to_string(),
            auth_mode: AuthMode::ApiKey,
            credentials_storage_path: storage_path,
            primary_credential_path: None,
            permitted_accounts: None,
            preferred_accounts: Vec::new(),
        }
    }

    async fn proxy_with_dynamic_source(
        base_url: String,
        dynamic_credential_source: DynamicCredentialSource,
        alternate_credentials: Vec<CredentialSet>,
    ) -> (LlmApiProxy, String) {
        let proxy = LlmApiProxy::new(ProxyConfig::default()).await.unwrap();
        let session_api_key = format!("sk-session-dynamic-{}", uuid::Uuid::new_v4().simple());

        proxy
            .prepare_session_extended(
                session_api_key.clone(),
                vec![ExtendedProviderDefinition {
                    provider: ProviderDefinition {
                        name: "openai".to_string(),
                        base_url,
                        headers: {
                            let mut headers = HashMap::new();
                            headers.insert(
                                "authorization".to_string(),
                                "Bearer primary-token".to_string(),
                            );
                            headers
                        },
                        auth_mode: AuthMode::ApiKey,
                        cloaking: false,
                        browser_backend: None,
                    },
                    alternate_credentials,
                    dynamic_credential_source: Some(dynamic_credential_source),
                }],
                vec![ModelMapping {
                    source_pattern: "gpt".to_string(),
                    provider: "openai".to_string(),
                    model: "gpt-4o".to_string(),
                }],
                "openai".to_string(),
                true,
            )
            .await
            .unwrap();

        (proxy, session_api_key)
    }

    fn switch_test_request(session_api_key: &str) -> ProxyRequest {
        ProxyRequest {
            client_format: ApiFormat::OpenAI,
            mode: ProxyMode::Live,
            payload: serde_json::json!({
                "model": "gpt-4o",
                "messages": [
                    {
                        "role": "user",
                        "content": "hello"
                    }
                ]
            }),
            headers: {
                let mut headers = HashMap::new();
                headers.insert(
                    "authorization".to_string(),
                    format!("Bearer {}", session_api_key),
                );
                headers
            },
            request_id: "switch-test".to_string(),
            streaming: false,
        }
    }

    /// Test: live proxy switches credentials and retries on a credential fault.
    #[tokio::test]
    async fn test_live_request_switches_credentials_on_429() {
        let (base_url, seen_authorizations) = spawn_switching_provider(false).await;
        let (proxy, session_api_key) = proxy_with_switching_session(base_url).await;

        let response = proxy.proxy_request(switch_test_request(&session_api_key)).await.unwrap();

        assert_eq!(response.status, 200);
        assert_eq!(response.payload["choices"][0]["message"]["content"], "ok");
        let seen = seen_authorizations.lock().unwrap().clone();
        assert_eq!(
            seen,
            vec![
                "Bearer primary-token".to_string(),
                "Bearer alt-token".to_string()
            ]
        );

        let second_response =
            proxy.proxy_request(switch_test_request(&session_api_key)).await.unwrap();

        assert_eq!(second_response.status, 200);
        let seen = seen_authorizations.lock().unwrap().clone();
        assert_eq!(
            seen,
            vec![
                "Bearer primary-token".to_string(),
                "Bearer alt-token".to_string(),
                "Bearer alt-token".to_string()
            ]
        );
    }

    /// Test: a later fault from the already-active alternate is not retried
    /// with the same alternate again.
    #[tokio::test]
    async fn test_active_alternate_fault_is_recorded_against_alternate() {
        let (base_url, seen_authorizations) = spawn_switch_then_fail_provider().await;
        let (proxy, session_api_key) = proxy_with_switching_session(base_url).await;

        let first_response =
            proxy.proxy_request(switch_test_request(&session_api_key)).await.unwrap();
        assert_eq!(first_response.status, 200);

        let second_error =
            proxy.proxy_request(switch_test_request(&session_api_key)).await.unwrap_err();
        assert!(matches!(second_error, Error::CredentialsExhausted { .. }));

        let seen = seen_authorizations.lock().unwrap().clone();
        assert_eq!(
            seen,
            vec![
                "Bearer primary-token".to_string(),
                "Bearer alt-token".to_string(),
                "Bearer alt-token".to_string(),
            ]
        );
    }

    /// Test: opaque bearer-token mode keeps provider-native routing while switching credentials.
    #[tokio::test]
    async fn test_bearer_token_mode_switches_without_subscription_routing() {
        let (base_url, seen_authorizations) = spawn_switching_provider(false).await;
        let (proxy, session_api_key) = proxy_with_switching_session_for_provider(
            base_url,
            "github".to_string(),
            AuthMode::BearerToken,
        )
        .await;

        let response = proxy.proxy_request(switch_test_request(&session_api_key)).await.unwrap();

        assert_eq!(response.status, 200);
        assert_eq!(response.payload["choices"][0]["message"]["content"], "ok");
        let seen = seen_authorizations.lock().unwrap().clone();
        assert_eq!(
            seen,
            vec![
                "Bearer primary-token".to_string(),
                "Bearer alt-token".to_string()
            ]
        );
    }

    /// A provider that answers `401` (Anthropic's `authentication_error`) to
    /// the primary token while `fail_primary` is set, and `200` otherwise.
    async fn spawn_auth_failure_provider(
        fail_primary: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        use axum::http::{HeaderMap, StatusCode};
        use axum::response::IntoResponse;
        use axum::{Json, Router, routing::post};

        let seen_authorizations = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let handler_seen = seen_authorizations.clone();
        let app = Router::new().route(
            "/v1/chat/completions",
            post(move |headers: HeaderMap| {
                let handler_seen = handler_seen.clone();
                let fail_primary = fail_primary.clone();
                async move {
                    let authorization = headers
                        .get("authorization")
                        .and_then(|value| value.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    handler_seen.lock().unwrap().push(authorization.clone());
                    if authorization == "Bearer primary-token"
                        && fail_primary.load(Ordering::SeqCst)
                    {
                        (
                            StatusCode::UNAUTHORIZED,
                            Json(serde_json::json!({
                                "type": "error",
                                "error": {
                                    "type": "authentication_error",
                                    "message": "invalid x-api-key"
                                }
                            })),
                        )
                            .into_response()
                    } else {
                        (StatusCode::OK, Json(openai_success_payload())).into_response()
                    }
                }
            }),
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        (format!("http://{}/v1", address), seen_authorizations)
    }

    /// The authorizations the provider saw since the last call.
    fn drain_seen(seen: &std::sync::Mutex<Vec<String>>) -> Vec<String> {
        std::mem::take(&mut *seen.lock().unwrap())
    }

    /// Decision Q95 in local mode (spec § Account health, § Local mode): a
    /// single `401` moves no session. The request is detoured once to the
    /// permitted alternate and the session stays on its account, whose next
    /// success heals it; `401`s persisting past the window (+0, +2m, +3m10s
    /// on the injected health clock) mark it unhealthy, and only then is the
    /// session switched, after which the account costs it no attempt.
    #[tokio::test]
    async fn test_local_switcher_moves_a_session_only_when_401s_persist() {
        let fail_primary = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let (base_url, seen) = spawn_auth_failure_provider(fail_primary.clone()).await;
        let (proxy, session_api_key) = proxy_with_switching_session(base_url).await;
        let primary = "Bearer primary-token".to_string();
        let alt = "Bearer alt-token".to_string();

        // One 401: detoured, not switched (twice: the session stays).
        for attempt in ["first", "second"] {
            let response =
                proxy.proxy_request(switch_test_request(&session_api_key)).await.unwrap();
            assert_eq!(
                response.status, 200,
                "{attempt}: the agent does not see the 401"
            );
            assert_eq!(
                drain_seen(&seen),
                [primary.clone(), alt.clone()],
                "{attempt}: the request is detoured once; the session keeps its account"
            );
        }
        // The account's next success heals it.
        fail_primary.store(false, Ordering::SeqCst);
        proxy.proxy_request(switch_test_request(&session_api_key)).await.unwrap();
        assert_eq!(drain_seen(&seen), [primary.as_str()]);

        // 401s that persist past the window.
        fail_primary.store(true, Ordering::SeqCst);
        for advance in [0, 2 * 60_000] {
            proxy.advance_account_health_clock(advance);
            proxy.proxy_request(switch_test_request(&session_api_key)).await.unwrap();
            assert_eq!(
                drain_seen(&seen),
                [primary.clone(), alt.clone()],
                "+{advance} ms: still detoured, not switched"
            );
        }
        proxy.advance_account_health_clock(70_000);
        let response = proxy.proxy_request(switch_test_request(&session_api_key)).await.unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(
            drain_seen(&seen),
            [primary.clone(), alt.clone()],
            "the 401 that met the rule switches the session"
        );
        proxy.proxy_request(switch_test_request(&session_api_key)).await.unwrap();
        assert_eq!(
            drain_seen(&seen),
            [alt.as_str()],
            "the session was switched: the unhealthy account costs it nothing"
        );
    }

    /// Decision Q95 in local mode: a single `401` with no permitted
    /// alternate goes to the agent as the provider's `401` (no switch was
    /// due, so it is not reported as exhausted credentials).
    #[tokio::test]
    async fn test_local_switcher_passes_a_single_401_on_without_an_alternate() {
        let fail_primary = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let (base_url, seen) = spawn_auth_failure_provider(fail_primary).await;
        let proxy = LlmApiProxy::new(ProxyConfig::default()).await.unwrap();
        let session_api_key = "sk-session-no-alternate".to_string();
        proxy
            .prepare_session_extended(
                session_api_key.clone(),
                vec![ExtendedProviderDefinition {
                    provider: ProviderDefinition {
                        name: "openai".to_string(),
                        base_url,
                        headers: HashMap::from([(
                            "authorization".to_string(),
                            "Bearer primary-token".to_string(),
                        )]),
                        auth_mode: AuthMode::ApiKey,
                        cloaking: false,
                        browser_backend: None,
                    },
                    alternate_credentials: Vec::new(),
                    dynamic_credential_source: None,
                }],
                vec![ModelMapping {
                    source_pattern: "gpt".to_string(),
                    provider: "openai".to_string(),
                    model: "gpt-4o".to_string(),
                }],
                "openai".to_string(),
                true,
            )
            .await
            .unwrap();

        let error = proxy.proxy_request(switch_test_request(&session_api_key)).await.unwrap_err();
        assert!(
            matches!(error, Error::Provider { status: 401, .. }),
            "the provider's 401 is passed on: {error:?}"
        );
        assert_eq!(drain_seen(&seen), ["Bearer primary-token".to_string()]);
    }

    /// Test: transient provider faults are retried without switching credentials.
    #[tokio::test]
    async fn test_live_request_retries_transient_505_without_switching() {
        let (base_url, seen_authorizations) = spawn_transient_provider().await;
        let (proxy, session_api_key) = proxy_with_switching_session(base_url).await;

        let response = proxy.proxy_request(switch_test_request(&session_api_key)).await.unwrap();

        assert_eq!(response.status, 200);
        assert_eq!(response.payload["choices"][0]["message"]["content"], "ok");
        let seen = seen_authorizations.lock().unwrap().clone();
        assert_eq!(
            seen,
            vec![
                "Bearer primary-token".to_string(),
                "Bearer primary-token".to_string()
            ]
        );
    }

    /// Spawn a fake upstream that returns `429 Too Many Requests` with a
    /// `Retry-After: <secs>` header on the first call, then succeeds. Used
    /// to exercise the production overload-retry path end-to-end at the
    /// HTTP layer.
    async fn spawn_overload_provider(
        retry_after_secs: u64,
    ) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        spawn_throttle_provider(
            retry_after_secs,
            serde_json::json!({
                "error": {
                    "message": "Server is temporarily limiting requests"
                }
            }),
        )
        .await
    }

    /// [`spawn_overload_provider`] whose `429` carries `body`.
    async fn spawn_throttle_provider(
        retry_after_secs: u64,
        body: serde_json::Value,
    ) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        use axum::http::{HeaderMap, HeaderValue, StatusCode};
        use axum::response::IntoResponse;
        use axum::{Json, Router, routing::post};

        let seen_authorizations = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let handler_seen = seen_authorizations.clone();
        let call_count = std::sync::Arc::new(AtomicU32::new(0));
        let handler_call_count = call_count.clone();
        let app = Router::new().route(
            "/v1/chat/completions",
            post(move |headers: HeaderMap| {
                let handler_seen = handler_seen.clone();
                let handler_call_count = handler_call_count.clone();
                let body = body.clone();
                async move {
                    let authorization = headers
                        .get("authorization")
                        .and_then(|value| value.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    handler_seen.lock().unwrap().push(authorization);

                    if handler_call_count.fetch_add(1, Ordering::SeqCst) == 0 {
                        let mut response_headers = HeaderMap::new();
                        response_headers.insert(
                            "Retry-After",
                            HeaderValue::from_str(&retry_after_secs.to_string()).unwrap(),
                        );
                        (StatusCode::TOO_MANY_REQUESTS, response_headers, Json(body))
                            .into_response()
                    } else {
                        (StatusCode::OK, Json(openai_success_payload())).into_response()
                    }
                }
            }),
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        (format!("http://{}/v1", address), seen_authorizations)
    }

    // ========================================================================
    // Provider overload absorption (specs/Halt-Discovery.md § "Provider
    // overload absorption"); Codex itself drives the same behaviour end to end
    // in tests/codex_overload_absorption.rs.
    // ========================================================================

    /// One scripted upstream answer: status, content type, body.
    type ScriptedAnswer = (u16, &'static str, String);

    const OVERLOAD_503_BODY: &str =
        r#"{"error":{"type":"server_error","code":"server_is_overloaded","message":"busy"}}"#;

    fn responses_sse(events: &[serde_json::Value]) -> String {
        events
            .iter()
            .map(|event| {
                format!(
                    "event: {}\ndata: {event}\n\n",
                    event["type"].as_str().unwrap()
                )
            })
            .collect()
    }

    fn sse_created() -> serde_json::Value {
        serde_json::json!({"type": "response.created", "response": {"id": "r", "status": "in_progress"}})
    }

    fn sse_delta() -> serde_json::Value {
        serde_json::json!({"type": "response.output_text.delta", "delta": "partial"})
    }

    fn sse_completed() -> serde_json::Value {
        serde_json::json!({"type": "response.completed", "response": {"id": "r", "status": "completed"}})
    }

    fn sse_overload_failed() -> serde_json::Value {
        serde_json::json!({"type": "response.failed", "response": {"id": "r", "status": "failed",
            "error": {"code": "server_is_overloaded", "message": "busy"}}})
    }

    /// An upstream that serves `/v1/responses` with `answers` in order (the
    /// last one repeats) and records the path of every request it receives,
    /// `/v1/chat/completions` included, so a misrouted request is visible.
    /// A `529` answer carries `Retry-After: 1`, the capacity throttle the
    /// credential-switching loop's overload hold honours.
    async fn spawn_responses_provider(
        answers: Vec<ScriptedAnswer>,
    ) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        use axum::http::{StatusCode, Uri, header};
        use axum::response::IntoResponse;

        let seen_paths = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let handler_paths = seen_paths.clone();
        let answers = std::sync::Arc::new(answers);
        let app = axum::Router::new().fallback(move |uri: Uri| {
            let handler_paths = handler_paths.clone();
            let answers = answers.clone();
            async move {
                let index = {
                    let mut paths = handler_paths.lock().unwrap();
                    paths.push(uri.path().to_string());
                    paths.len() - 1
                };
                if uri.path() != "/v1/responses" {
                    return (StatusCode::NOT_FOUND, "no such endpoint").into_response();
                }
                let (status, content_type, body) = answers[index.min(answers.len() - 1)].clone();
                let mut response = (
                    StatusCode::from_u16(status).unwrap(),
                    [(header::CONTENT_TYPE, content_type)],
                    body,
                )
                    .into_response();
                if status == 529 {
                    response
                        .headers_mut()
                        .insert(header::RETRY_AFTER, header::HeaderValue::from_static("1"));
                }
                response
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (format!("http://{address}/v1"), seen_paths)
    }

    /// A proxy whose session routes `gpt*` to `base_url` with one credential.
    async fn proxy_for_responses(
        base_url: String,
        auto_switch: bool,
        overload: crate::overload::OverloadPolicy,
    ) -> (LlmApiProxy, String) {
        let config = ProxyConfig {
            overload,
            ..ProxyConfig::default()
        };
        let proxy = LlmApiProxy::new(config).await.unwrap();
        let session_api_key = "sk-session-overload-test".to_string();
        proxy
            .prepare_session_extended(
                session_api_key.clone(),
                vec![ExtendedProviderDefinition {
                    provider: ProviderDefinition {
                        name: "openai".to_string(),
                        base_url,
                        headers: HashMap::from([(
                            "authorization".to_string(),
                            "Bearer primary-token".to_string(),
                        )]),
                        auth_mode: AuthMode::ApiKey,
                        cloaking: false,
                        browser_backend: None,
                    },
                    alternate_credentials: Vec::new(),
                    dynamic_credential_source: None,
                }],
                vec![ModelMapping {
                    source_pattern: "gpt".to_string(),
                    provider: "openai".to_string(),
                    model: "gpt-4o".to_string(),
                }],
                "openai".to_string(),
                auto_switch,
            )
            .await
            .unwrap();
        (proxy, session_api_key)
    }

    fn responses_request(session_api_key: &str) -> ProxyRequest {
        ProxyRequest {
            client_format: ApiFormat::OpenAIResponses,
            mode: ProxyMode::Live,
            payload: serde_json::json!({"model": "gpt-4o", "input": "hello", "stream": true}),
            headers: HashMap::from([(
                "authorization".to_string(),
                format!("Bearer {session_api_key}"),
            )]),
            request_id: "overload-test".to_string(),
            streaming: true,
        }
    }

    fn fast_overload_policy() -> crate::overload::OverloadPolicy {
        crate::overload::OverloadPolicy::with_overrides(None, Some(5))
    }

    /// Regression: an OpenAI Responses request through an API-key provider is
    /// sent to the provider's `/v1/responses`. `send_provider_request` used to
    /// pick the path from the provider's format alone and post the Responses
    /// payload to `/v1/chat/completions`, where no Responses endpoint lives.
    #[tokio::test]
    async fn responses_request_is_sent_to_the_responses_endpoint() {
        let ok = responses_sse(&[sse_created(), sse_delta(), sse_completed()]);
        let (base_url, seen) =
            spawn_responses_provider(vec![(200, "text/event-stream", ok.clone())]).await;
        for auto_switch in [false, true] {
            seen.lock().unwrap().clear();
            let (proxy, key) =
                proxy_for_responses(base_url.clone(), auto_switch, fast_overload_policy()).await;
            let response = proxy.proxy_request(responses_request(&key)).await.unwrap();
            assert_eq!(*seen.lock().unwrap(), vec!["/v1/responses".to_string()]);
            assert_eq!(response.sse_data.as_deref(), Some(ok.as_str()));
        }
        assert_eq!(
            upstream_path_suffix(ApiFormat::OpenAI, ApiFormat::OpenAI),
            "chat/completions"
        );
        assert_eq!(
            upstream_path_suffix(ApiFormat::Anthropic, ApiFormat::OpenAIResponses),
            "messages"
        );
    }

    /// A `503 server_is_overloaded` without `Retry-After` is retried with
    /// backoff (with or without credential switching) and counted as one
    /// absorbed episode of two attempts.
    #[tokio::test]
    async fn overload_503_without_retry_after_is_absorbed() {
        let ok = responses_sse(&[sse_created(), sse_delta(), sse_completed()]);
        for auto_switch in [false, true] {
            let (base_url, seen) = spawn_responses_provider(vec![
                (503, "application/json", OVERLOAD_503_BODY.to_string()),
                (503, "application/json", OVERLOAD_503_BODY.to_string()),
                (200, "text/event-stream", ok.clone()),
            ])
            .await;
            let (proxy, key) =
                proxy_for_responses(base_url, auto_switch, fast_overload_policy()).await;
            let response = proxy.proxy_request(responses_request(&key)).await.unwrap();
            assert_eq!(response.sse_data.as_deref(), Some(ok.as_str()));
            assert_eq!(seen.lock().unwrap().len(), 3, "auto_switch={auto_switch}");
            let absorbed = response.rate_limit_absorbed.expect("absorbed episode");
            assert_eq!(absorbed.attempts, 2, "auto_switch={auto_switch}");
        }
    }

    /// Session-Analytics M7 D2: the absorbed episode records what the held
    /// answer was, which the prevented-halts metric counts as
    /// `proxy.overload` or `proxy.rate_limit`. A `529` (the credential
    /// loop's capacity hold), a `503 server_is_overloaded` (the Responses
    /// absorption, with and without credential switching) and a `429` whose
    /// body names Anthropic's capacity throttle are overloads; a `429` that
    /// names no overload is a rate limit.
    #[tokio::test]
    async fn absorbed_hold_records_whether_it_was_a_rate_limit_or_an_overload() {
        use ah_rest_api_contract::ProxyHoldReason;
        let ok = responses_sse(&[sse_created(), sse_delta(), sse_completed()]);
        let capacity = r#"{"error":{"type":"overloaded_error","message":"capacity"}}"#;

        let (base_url, _) = spawn_responses_provider(vec![
            (529, "application/json", capacity.to_string()),
            (200, "text/event-stream", ok.clone()),
        ])
        .await;
        let (proxy, key) = proxy_for_responses(base_url, true, fast_overload_policy()).await;
        let response = proxy.proxy_request(responses_request(&key)).await.unwrap();
        assert_eq!(
            response.rate_limit_absorbed.map(|episode| (episode.attempts, episode.reason)),
            Some((1, ProxyHoldReason::Overload)),
            "a 529 capacity hold"
        );

        for auto_switch in [false, true] {
            let (base_url, _) = spawn_responses_provider(vec![
                (503, "application/json", OVERLOAD_503_BODY.to_string()),
                (200, "text/event-stream", ok.clone()),
            ])
            .await;
            let (proxy, key) =
                proxy_for_responses(base_url, auto_switch, fast_overload_policy()).await;
            let response = proxy.proxy_request(responses_request(&key)).await.unwrap();
            assert_eq!(
                response.rate_limit_absorbed.map(|episode| episode.reason),
                Some(ProxyHoldReason::Overload),
                "a 503 server_is_overloaded, auto_switch={auto_switch}"
            );
        }

        let (base_url, _) = spawn_throttle_provider(
            1,
            serde_json::json!({"error": {"type": "rate_limit_error", "message": "Too many requests"}}),
        )
        .await;
        let (proxy, key) = proxy_with_switching_session(base_url).await;
        let response = proxy.proxy_request(switch_test_request(&key)).await.unwrap();
        assert_eq!(
            response.rate_limit_absorbed.map(|episode| (episode.attempts, episode.reason)),
            Some((1, ProxyHoldReason::RateLimit)),
            "a 429 that names no overload"
        );

        let (base_url, _) = spawn_overload_provider(1).await;
        let (proxy, key) = proxy_with_switching_session(base_url).await;
        let response = proxy.proxy_request(switch_test_request(&key)).await.unwrap();
        assert_eq!(
            response.rate_limit_absorbed.map(|episode| episode.reason),
            Some(ProxyHoldReason::Overload),
            "a 429 naming Anthropic's capacity throttle"
        );
    }

    /// The hold-back on the buffered path: an overload `response.failed`
    /// before output is retried; one after output is relayed as a retryable
    /// failure carrying a retry delay.
    #[tokio::test]
    async fn overload_failed_event_retried_before_output_rewritten_after() {
        let ok = responses_sse(&[sse_created(), sse_delta(), sse_completed()]);
        let (base_url, seen) = spawn_responses_provider(vec![
            (
                200,
                "text/event-stream",
                responses_sse(&[sse_created(), sse_overload_failed()]),
            ),
            (200, "text/event-stream", ok.clone()),
        ])
        .await;
        let (proxy, key) = proxy_for_responses(base_url, false, fast_overload_policy()).await;
        let response = proxy.proxy_request(responses_request(&key)).await.unwrap();
        assert_eq!(response.sse_data.as_deref(), Some(ok.as_str()));
        assert_eq!(seen.lock().unwrap().len(), 2);
        assert_eq!(
            response.rate_limit_absorbed.map(|episode| episode.attempts),
            Some(1)
        );

        let after = responses_sse(&[sse_created(), sse_delta(), sse_overload_failed()]);
        let (base_url, seen) =
            spawn_responses_provider(vec![(200, "text/event-stream", after)]).await;
        let (proxy, key) = proxy_for_responses(base_url, false, fast_overload_policy()).await;
        let response = proxy.proxy_request(responses_request(&key)).await.unwrap();
        assert_eq!(
            seen.lock().unwrap().len(),
            1,
            "output was already produced: no retry"
        );
        let sse = response.sse_data.clone().unwrap();
        let failed: serde_json::Value = serde_json::from_str(
            sse.split("\n\n")
                .find(|event| event.contains("response.failed"))
                .and_then(|event| event.lines().find_map(|line| line.strip_prefix("data: ")))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            failed["response"]["error"]["code"],
            crate::overload::RETRYABLE_HANDOFF_CODE
        );
        assert_eq!(failed["response"]["error"]["headers"]["retry-after"], "1");
        assert_eq!(
            response.rate_limit_absorbed.map(|episode| episode.attempts),
            Some(1)
        );
    }

    /// With the budget spent, the overload is returned as a retryable `503`
    /// with `Retry-After`, after exactly one upstream request, and nothing is
    /// counted as absorbed.
    #[tokio::test]
    async fn overload_budget_exhaustion_hands_off_with_retry_after() {
        let (base_url, seen) = spawn_responses_provider(vec![(
            503,
            "application/json",
            OVERLOAD_503_BODY.to_string(),
        )])
        .await;
        let policy = crate::overload::OverloadPolicy::with_overrides(Some(0), Some(5));
        for auto_switch in [false, true] {
            seen.lock().unwrap().clear();
            let (proxy, key) = proxy_for_responses(base_url.clone(), auto_switch, policy).await;
            let error = proxy.proxy_request(responses_request(&key)).await.unwrap_err();
            let Error::Provider {
                status,
                message,
                retry_after,
                headers,
                ..
            } = error
            else {
                panic!("expected the provider error, got {error:?}");
            };
            assert_eq!(status, 503);
            assert_eq!(retry_after, Some(Duration::from_secs(1)));
            assert_eq!(headers.get("retry-after").map(String::as_str), Some("1"));
            let body: serde_json::Value = serde_json::from_str(&message).unwrap();
            assert_eq!(
                body["error"]["code"],
                crate::overload::RETRYABLE_HANDOFF_CODE
            );
            assert_eq!(seen.lock().unwrap().len(), 1, "auto_switch={auto_switch}");
        }
    }

    /// The non-transient classes are returned exactly as the provider sent
    /// them, after one upstream request.
    #[tokio::test]
    async fn non_transient_classes_are_never_retried() {
        let classes = [
            (
                400,
                r#"{"error":{"type":"invalid_request_error","code":"context_length_exceeded"}}"#,
            ),
            (
                429,
                r#"{"error":{"type":"insufficient_quota","code":"insufficient_quota"}}"#,
            ),
            (
                429,
                r#"{"error":{"type":"billing_error","code":"credit_balance_exhausted"}}"#,
            ),
            (
                429,
                r#"{"error":{"code":"organization_spend_limit_exceeded"}}"#,
            ),
            (429, r#"{"error":{"code":"project_spend_limit_exceeded"}}"#),
            (429, r#"{"error":{"type":"usage_not_included"}}"#),
            (429, r#"{"error":{"type":"usage_limit_reached"}}"#),
            (400, r#"{"error":{"code":"cyber_policy"}}"#),
            (400, r#"{"error":{"code":"bio_policy"}}"#),
            (400, r#"{"error":{"code":"misalignment_policy_violation"}}"#),
            (
                400,
                r#"{"error":{"type":"invalid_request_error","code":"invalid_request"}}"#,
            ),
        ];
        for (expected_status, body) in classes {
            let (base_url, seen) = spawn_responses_provider(vec![(
                expected_status,
                "application/json",
                body.to_string(),
            )])
            .await;
            let (proxy, key) = proxy_for_responses(base_url, false, fast_overload_policy()).await;
            let error = proxy.proxy_request(responses_request(&key)).await.unwrap_err();
            let Error::Provider {
                status, message, ..
            } = error
            else {
                panic!("{body}: expected the provider error, got {error:?}");
            };
            assert_eq!((status, message.as_str()), (expected_status, body));
            assert_eq!(seen.lock().unwrap().len(), 1, "{body} must not be retried");
        }
    }

    /// One request has one overload budget (`specs/Halt-Discovery.md` §
    /// "Provider overload absorption": "within the existing overload-hold
    /// budget"): the `server_is_overloaded` absorption and the
    /// credential-switching loop's 429/529 capacity hold charge the same
    /// tracker. Here the budget (1.5 s) covers the two short 503 backoffs and
    /// one 1 s capacity hold but not a second one, so the second 529 is
    /// surfaced after four requests. With a budget per mechanism, the second
    /// hold would have been granted and the fifth request would have succeeded.
    #[tokio::test]
    async fn overload_absorption_and_capacity_hold_share_one_budget() {
        let ok = responses_sse(&[sse_created(), sse_delta(), sse_completed()]);
        let capacity = r#"{"error":{"type":"overloaded_error","message":"capacity"}}"#;
        let (base_url, seen) = spawn_responses_provider(vec![
            (503, "application/json", OVERLOAD_503_BODY.to_string()),
            (529, "application/json", capacity.to_string()),
            (503, "application/json", OVERLOAD_503_BODY.to_string()),
            (529, "application/json", capacity.to_string()),
            (200, "text/event-stream", ok),
        ])
        .await;
        let policy = crate::overload::OverloadPolicy::with_overrides(Some(1_500), Some(5));
        let (proxy, key) = proxy_for_responses(base_url, true, policy).await;
        let started = std::time::Instant::now();
        let error = proxy.proxy_request(responses_request(&key)).await.unwrap_err();
        let Error::Provider { status, .. } = error else {
            panic!("expected the provider error, got {error:?}");
        };
        assert_eq!(status, 529, "the second capacity hold is past the budget");
        assert_eq!(seen.lock().unwrap().len(), 4);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "held for one budget only: {:?}",
            started.elapsed()
        );
    }

    /// A stream overload handed to the agent after the budget is spent is
    /// not a prevented halt, even though the proxy retried it before: the
    /// overload reached the agent, so no `rate_limit_absorbed` episode is
    /// published (`specs/Halt-Discovery.md` § "Count it").
    #[tokio::test]
    async fn stream_overload_handed_off_after_retries_is_not_counted() {
        let failed = responses_sse(&[sse_created(), sse_overload_failed()]);
        let (base_url, seen) =
            spawn_responses_provider(vec![(200, "text/event-stream", failed)]).await;
        // Backoffs of 5, 10 and 20 ms: two fit in the 20 ms budget.
        let policy = crate::overload::OverloadPolicy::with_overrides(Some(20), Some(5));
        let (proxy, key) = proxy_for_responses(base_url, false, policy).await;
        let response = proxy.proxy_request(responses_request(&key)).await.unwrap();
        assert_eq!(
            seen.lock().unwrap().len(),
            3,
            "two retries, then the hand-off"
        );
        let sse = response.sse_data.clone().unwrap();
        assert!(
            sse.contains(crate::overload::RETRYABLE_HANDOFF_CODE),
            "handed over as a retryable error: {sse}"
        );
        assert_eq!(response.rate_limit_absorbed, None);
    }

    /// Integration test for the new overload-retry path. The mock upstream
    /// returns `429 + Retry-After: 2` on the first call and a normal 200
    /// payload on the second. The proxy must:
    ///
    /// 1. Honor the `Retry-After` header (sleep ~2 s, not retry immediately
    ///    like the existing TransientError path's 100 ms × 2).
    /// 2. Re-issue on the SAME credentials (no credential switch — this is
    ///    a capacity throttle, not a per-key quota error).
    /// 3. Deliver the second-attempt response to the caller without
    ///    surfacing the 429 error.
    ///
    /// This is the lowest-layer test that exercises the full
    /// `send_provider_request_with_credential_switching` retry loop against
    /// a real HTTP server, so it pins the contract that production Claude
    /// Code requests will follow when Anthropic returns a capacity throttle.
    #[tokio::test]
    async fn test_live_request_honors_upstream_retry_after_on_429() {
        let (base_url, seen_authorizations) = spawn_overload_provider(2).await;
        let (proxy, session_api_key) = proxy_with_switching_session(base_url).await;

        let start = Instant::now();
        let response = proxy
            .proxy_request(switch_test_request(&session_api_key))
            .await
            .expect("proxy should deliver the second-attempt response");
        let elapsed = start.elapsed();

        assert_eq!(response.status, 200);
        assert_eq!(response.payload["choices"][0]["message"]["content"], "ok");
        // Wall-clock must show the proxy actually slept for the
        // Retry-After window. Lower bound catches the case where the
        // overload path never fired and the 429 fell straight through to
        // credential switching (which would retry immediately).
        assert!(
            elapsed >= Duration::from_secs(2),
            "Proxy did not honor Retry-After=2s; elapsed={elapsed:?}"
        );
        // Upper bound: 2 s wait + small overhead. A much longer elapsed
        // would mean the retry path fired multiple times or fell through
        // to the slow exponential-backoff branches.
        assert!(
            elapsed < Duration::from_secs(15),
            "Proxy waited far longer than the single Retry-After=2s window; elapsed={elapsed:?}"
        );

        // Credentials must remain on the primary account for both
        // attempts — a capacity throttle is not a credential error.
        let seen = seen_authorizations.lock().unwrap().clone();
        assert_eq!(
            seen,
            vec![
                "Bearer primary-token".to_string(),
                "Bearer primary-token".to_string()
            ],
            "Overload retry must reuse the same credentials; saw {seen:?}"
        );
    }

    /// Test: live proxy returns a clear error after all credentials fail.
    #[tokio::test]
    async fn test_live_request_reports_exhausted_credentials() {
        let (base_url, seen_authorizations) = spawn_switching_provider(true).await;
        let (proxy, session_api_key) = proxy_with_switching_session(base_url).await;

        let error = proxy.proxy_request(switch_test_request(&session_api_key)).await.unwrap_err();

        assert!(matches!(error, Error::CredentialsExhausted { .. }));
        let seen = seen_authorizations.lock().unwrap().clone();
        assert_eq!(
            seen,
            vec![
                "Bearer primary-token".to_string(),
                "Bearer alt-token".to_string()
            ]
        );
    }

    /// Test: dynamic credential sources pick up accounts added after session preparation.
    #[tokio::test]
    async fn test_dynamic_credentials_pick_up_added_account() {
        let temp_dir = tempfile::tempdir().unwrap();
        let credentials_storage_path = temp_dir.path().join("credentials");
        let credentials_config = ah_credentials::CredentialsConfig {
            storage_path: Some(credentials_storage_path.clone()),
            ..Default::default()
        };

        let (base_url, seen_authorizations) = spawn_switching_provider(false).await;
        let (proxy, session_api_key) = proxy_with_dynamic_source(
            base_url,
            codex_dynamic_source(credentials_storage_path),
            vec![],
        )
        .await;

        write_codex_account(&credentials_config, "added-after-launch", "alt-token").await;

        let response = proxy.proxy_request(switch_test_request(&session_api_key)).await.unwrap();

        assert_eq!(response.status, 200);
        let seen = seen_authorizations.lock().unwrap().clone();
        assert_eq!(
            seen,
            vec![
                "Bearer primary-token".to_string(),
                "Bearer alt-token".to_string()
            ]
        );
    }

    /// Test (RAR3, `RAR-AREQ4`): a dynamic credential reload stays inside the
    /// session's repository LLM policy. An account the governed repositories
    /// exclude is never loaded as an alternate, even though it is active,
    /// compatible and listed first in the registry.
    #[tokio::test]
    async fn test_dynamic_credentials_skip_accounts_outside_repo_policy() {
        let temp_dir = tempfile::tempdir().unwrap();
        let credentials_storage_path = temp_dir.path().join("credentials");
        let credentials_config = ah_credentials::CredentialsConfig {
            storage_path: Some(credentials_storage_path.clone()),
            ..Default::default()
        };
        write_codex_account(&credentials_config, "personal-codex", "personal-token").await;
        write_codex_account(&credentials_config, "corp-codex", "alt-token").await;

        let mut dynamic_source = codex_dynamic_source(credentials_storage_path.clone());
        dynamic_source.permitted_accounts = Some(vec!["corp-codex".to_string()]);
        let names: Vec<String> = dynamic_source
            .load_alternate_credentials()
            .await
            .unwrap()
            .into_iter()
            .map(|set| set.account_name)
            .collect();
        assert_eq!(names, vec!["corp-codex".to_string()]);

        let (base_url, seen_authorizations) = spawn_switching_provider(false).await;
        let (proxy, session_api_key) =
            proxy_with_dynamic_source(base_url, dynamic_source, vec![]).await;
        let response = proxy.proxy_request(switch_test_request(&session_api_key)).await.unwrap();
        assert_eq!(response.status, 200);
        let seen = seen_authorizations.lock().unwrap().clone();
        assert_eq!(
            seen,
            vec![
                "Bearer primary-token".to_string(),
                "Bearer alt-token".to_string()
            ]
        );

        // Negative control: without a policy the excluded account is a
        // candidate again.
        let unrestricted: Vec<String> = codex_dynamic_source(credentials_storage_path)
            .load_alternate_credentials()
            .await
            .unwrap()
            .into_iter()
            .map(|set| set.account_name)
            .collect();
        assert!(
            unrestricted.contains(&"personal-codex".to_string()),
            "{unrestricted:?}"
        );
    }

    /// Test: dynamic credential refresh checks the primary account's AH-managed
    /// home before rotating to other accounts, so token refreshes performed by
    /// the third-party agent become usable by the proxy immediately.
    #[tokio::test]
    async fn test_dynamic_credentials_pick_up_refreshed_primary_home() {
        let temp_dir = tempfile::tempdir().unwrap();
        let credentials_storage_path = temp_dir.path().join("credentials");
        let credentials_config = ah_credentials::CredentialsConfig {
            storage_path: Some(credentials_storage_path.clone()),
            ..Default::default()
        };
        let primary_account =
            write_codex_account(&credentials_config, "primary", "registry-primary-token").await;

        tokio::time::sleep(Duration::from_millis(20)).await;
        let primary_credential_path = temp_dir.path().join("agent-home/.codex/auth.json");
        tokio::fs::create_dir_all(primary_credential_path.parent().unwrap())
            .await
            .unwrap();
        tokio::fs::write(
            &primary_credential_path,
            serde_json::to_vec(&serde_json::json!({ "OPENAI_API_KEY": "alt-token" })).unwrap(),
        )
        .await
        .unwrap();

        let mut dynamic_source = codex_dynamic_source(credentials_storage_path);
        dynamic_source.primary_credential_path = Some(primary_credential_path);

        let (base_url, seen_authorizations) = spawn_switching_provider(false).await;
        let (proxy, session_api_key) =
            proxy_with_dynamic_source(base_url, dynamic_source, vec![]).await;

        let response = proxy.proxy_request(switch_test_request(&session_api_key)).await.unwrap();

        assert_eq!(response.status, 200);
        let seen = seen_authorizations.lock().unwrap().clone();
        assert_eq!(
            seen,
            vec![
                "Bearer primary-token".to_string(),
                "Bearer alt-token".to_string()
            ]
        );

        let synced_credentials = ah_credentials::storage::read_account_credentials(
            &credentials_config,
            &primary_account,
            None,
        )
        .await
        .unwrap();
        assert_eq!(
            synced_credentials,
            serde_json::json!({ "OPENAI_API_KEY": "alt-token" })
        );
    }

    /// Test: dynamic credential refresh removes accounts deleted after session preparation.
    #[tokio::test]
    async fn test_dynamic_credentials_drop_removed_account() {
        let temp_dir = tempfile::tempdir().unwrap();
        let credentials_storage_path = temp_dir.path().join("credentials");
        let credentials_config = ah_credentials::CredentialsConfig {
            storage_path: Some(credentials_storage_path.clone()),
            ..Default::default()
        };
        write_codex_account(&credentials_config, "removed-after-launch", "alt-token").await;

        let static_alternate = CredentialSet {
            account_name: "removed-after-launch".to_string(),
            headers: {
                let mut headers = HashMap::new();
                headers.insert("authorization".to_string(), "Bearer alt-token".to_string());
                headers
            },
            priority: 1,
        };

        let (base_url, seen_authorizations) = spawn_switching_provider(false).await;
        let (proxy, session_api_key) = proxy_with_dynamic_source(
            base_url,
            codex_dynamic_source(credentials_storage_path),
            vec![static_alternate],
        )
        .await;

        remove_codex_account(&credentials_config, "removed-after-launch").await;

        let error = proxy.proxy_request(switch_test_request(&session_api_key)).await.unwrap_err();

        assert!(matches!(error, Error::CredentialsExhausted { .. }));
        let seen = seen_authorizations.lock().unwrap().clone();
        assert_eq!(seen, vec!["Bearer primary-token".to_string()]);
    }

    /// Test: get_next_credential returns alternates in order.
    #[tokio::test]
    async fn test_get_next_credential_returns_alternates() {
        let mut session_config = SessionConfig {
            providers: HashMap::new(),
            model_mappings: vec![],
            default_provider: "test".to_string(),
            created_at: Instant::now(),
            last_used: Instant::now(),
            alternate_credentials: {
                let mut m = HashMap::new();
                m.insert(
                    "test".to_string(),
                    vec![
                        CredentialSet {
                            account_name: "alt1".to_string(),
                            headers: {
                                let mut h = HashMap::new();
                                h.insert("Auth".to_string(), "token1".to_string());
                                h
                            },
                            priority: 1,
                        },
                        CredentialSet {
                            account_name: "alt2".to_string(),
                            headers: {
                                let mut h = HashMap::new();
                                h.insert("Auth".to_string(), "token2".to_string());
                                h
                            },
                            priority: 2,
                        },
                    ],
                );
                m
            },
            dynamic_credential_sources: HashMap::new(),
            credential_state: {
                let mut m = HashMap::new();
                m.insert("test".to_string(), ProviderCredentialState::default());
                m
            },
            auto_switch_enabled: true,
            rate_limit_wait: RateLimitWaitPolicy::default(),
            account_binding: None,
        };

        // First call gets alt1
        let (headers1, name1) = get_next_credential(&session_config, "test").unwrap();
        assert_eq!(name1, "alt1");
        assert_eq!(headers1.get("Auth").unwrap(), "token1");

        // Simulate advancing the index
        session_config.credential_state.get_mut("test").unwrap().current_index = 1;

        // Second call gets alt2
        let (headers2, name2) = get_next_credential(&session_config, "test").unwrap();
        assert_eq!(name2, "alt2");
        assert_eq!(headers2.get("Auth").unwrap(), "token2");

        // Simulate advancing past the end
        session_config.credential_state.get_mut("test").unwrap().current_index = 2;

        // Third call returns None (exhausted)
        assert!(get_next_credential(&session_config, "test").is_none());
    }

    /// Test: has_more_credentials reports correctly.
    #[tokio::test]
    async fn test_has_more_credentials() {
        let session_config = SessionConfig {
            providers: HashMap::new(),
            model_mappings: vec![],
            default_provider: "test".to_string(),
            created_at: Instant::now(),
            last_used: Instant::now(),
            alternate_credentials: {
                let mut m = HashMap::new();
                m.insert(
                    "test".to_string(),
                    vec![CredentialSet {
                        account_name: "alt1".to_string(),
                        headers: HashMap::new(),
                        priority: 1,
                    }],
                );
                m
            },
            dynamic_credential_sources: HashMap::new(),
            credential_state: {
                let mut m = HashMap::new();
                m.insert("test".to_string(), ProviderCredentialState::default());
                m
            },
            auto_switch_enabled: true,
            rate_limit_wait: RateLimitWaitPolicy::default(),
            account_binding: None,
        };

        // Initially has more credentials
        assert!(has_more_credentials(&session_config, "test"));

        // Provider without credentials
        assert!(!has_more_credentials(&session_config, "other"));
    }

    /// Test: all-credentials-exhausted scenario.
    ///
    /// Verifies M9 Verification Requirement 8:
    /// "Integration test for all-credentials-exhausted: proxy returns clear error
    /// when no accounts remain."
    #[test]
    fn test_all_credentials_exhausted() {
        let session_config = SessionConfig {
            providers: HashMap::new(),
            model_mappings: vec![],
            default_provider: "test".to_string(),
            created_at: Instant::now(),
            last_used: Instant::now(),
            alternate_credentials: {
                let mut m = HashMap::new();
                m.insert(
                    "test".to_string(),
                    vec![CredentialSet {
                        account_name: "only-alt".to_string(),
                        headers: HashMap::new(),
                        priority: 1,
                    }],
                );
                m
            },
            dynamic_credential_sources: HashMap::new(),
            credential_state: {
                let mut m = HashMap::new();
                // Initialize with current_index = 1 (past all alternates) and exhausted = true
                let state = ProviderCredentialState {
                    current_index: 1,
                    exhausted: true,
                    ..Default::default()
                };
                m.insert("test".to_string(), state);
                m
            },
            auto_switch_enabled: true,
            rate_limit_wait: RateLimitWaitPolicy::default(),
            account_binding: None,
        };

        // Should return None when exhausted
        assert!(get_next_credential(&session_config, "test").is_none());
        assert!(!has_more_credentials(&session_config, "test"));
    }

    /// The proxy's objective prevented-halt evidence (promoted from `warn!`
    /// logs) materializes into the recorded `SessionEvent`s the prevented-halts
    /// metric counts, with all absorbed-throttle attempts of one request folded
    /// into a single episode (Session-Analytics M1;
    /// specs/Prevented-Halts-Metric.md).
    #[test]
    fn prevented_halt_evidence_materializes_objective_session_events() {
        use ah_rest_api_contract::SessionEvent;

        let mut timing = RequestWaitTiming::default();
        // Two absorbed throttle attempts of ONE request → one episode, whose
        // reason is the first held answer's.
        timing.add_rate_limit_absorb_attempt(1000, ah_rest_api_contract::ProxyHoldReason::Overload);
        timing
            .add_rate_limit_absorb_attempt(2000, ah_rest_api_contract::ProxyHoldReason::RateLimit);
        // One successful transparent rotation.
        timing.add_rotation(CredentialRotation {
            provider: "anthropic".to_string(),
            account_rotated_to: "acct-b".to_string(),
            trigger_status: 429,
        });

        let absorbed = timing
            .prevented_halts
            .rate_limit_absorbed
            .as_ref()
            .expect("an absorbed-throttle episode was opened");
        assert_eq!(absorbed.attempts, 2);
        assert_eq!(absorbed.cumulative_wait_ms, 3000);
        assert_eq!(
            absorbed.reason,
            ah_rest_api_contract::ProxyHoldReason::Overload
        );

        let events = timing.prevented_halts.to_session_events("req-42", 500);
        assert_eq!(
            events.len(),
            3,
            "one rotation event + one rate-limit event + its reason"
        );
        // The reason follows the hold it refines (Session-Analytics M7 D2).
        match &events[1..] {
            [
                SessionEvent::ProxyRateLimitAbsorbed(_),
                SessionEvent::ProxyRateLimitAbsorbedReason(reason),
            ] => {
                assert_eq!(reason.upstream_request_id, b"req-42");
                assert_eq!(
                    reason.reason,
                    ah_rest_api_contract::ProxyHoldReason::Overload
                );
            }
            other => panic!("expected the hold, then its reason: {other:?}"),
        }

        let rotated = events
            .iter()
            .find_map(|e| match e {
                SessionEvent::ProxyCredentialRotated(ev) => Some(ev),
                _ => None,
            })
            .expect("a ProxyCredentialRotated event");
        assert_eq!(
            String::from_utf8_lossy(&rotated.upstream_request_id),
            "req-42"
        );
        assert_eq!(
            String::from_utf8_lossy(&rotated.account_rotated_to),
            "acct-b"
        );
        assert_eq!(rotated.trigger_status, 429);

        let absorbed_ev = events
            .iter()
            .find_map(|e| match e {
                SessionEvent::ProxyRateLimitAbsorbed(ev) => Some(ev),
                _ => None,
            })
            .expect("a ProxyRateLimitAbsorbed event");
        assert_eq!(
            String::from_utf8_lossy(&absorbed_ev.upstream_request_id),
            "req-42"
        );
        assert_eq!(absorbed_ev.attempts, 2);
        assert_eq!(absorbed_ev.cumulative_wait_ms, 3000);
    }
}

#[cfg(test)]
mod otel_trace_propagation_tests {
    //! OpenTelemetry export M1: W3C trace context propagation from the task
    //! executor through the recorder into the proxy, and its isolation from
    //! the upstream provider
    //! (`specs/OpenTelemetry-Observability-Export.md` § "W3C Trace Context
    //! Propagation Across Process Boundaries").
    //!
    //! Mocks, and why:
    //! - a local mock LLM upstream (an axum route answering an OpenAI Chat
    //!   Completions body): the negative control is about the raw headers a
    //!   provider *receives*, so the test needs the far side of the proxy's
    //!   egress, and real providers are not reachable from tests;
    //! - `ah_otel::test_support::OtlpHttpReceiver`, an in-process OTLP/HTTP
    //!   collector: the assertions are about the spans actually serialized on
    //!   the wire, decoded with the official protobuf messages.
    //!
    //! The executor and recorder hops run the same functions their crates run
    //! in production (`ah_otel::SessionTraceIds::derive`, which
    //! `TaskExecutor::session_trace_env` calls, and
    //! `ah_recorder::trace_context::SessionTrace`); the proxy hop is the real
    //! `LlmApiProxy::proxy_request` path.
    use super::*;
    use crate::config::ProxyConfig;
    use ah_otel::test_support::{OtlpHttpReceiver, TestLog, span_string_attribute};
    use ah_otel::{
        ContentPolicy, ExportPipeline, ExporterSettings, SpanKind, SpanRecord, TelemetryEmitter,
    };
    use ah_recorder::trace_context::SessionTrace;

    /// A provider that answers every Chat Completions request with a fixed
    /// completion and records the raw request headers it received.
    async fn spawn_header_recording_upstream()
    -> (String, Arc<std::sync::Mutex<Vec<axum::http::HeaderMap>>>) {
        use axum::http::HeaderMap;
        use axum::{Json, Router, routing::post};
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let handler_seen = Arc::clone(&seen);
        let app = Router::new().route(
            "/v1/chat/completions",
            post(move |headers: HeaderMap| {
                let handler_seen = Arc::clone(&handler_seen);
                async move {
                    handler_seen.lock().unwrap().push(headers);
                    Json(serde_json::json!({
                        "id": "chatcmpl-otel",
                        "object": "chat.completion",
                        "created": 0,
                        "model": "gpt-4o",
                        "choices": [{
                            "index": 0,
                            "message": {"role": "assistant", "content": "ok"},
                            "finish_reason": "stop"
                        }],
                        "usage": {"prompt_tokens": 3, "completion_tokens": 1, "total_tokens": 4}
                    }))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (format!("http://{address}/v1"), seen)
    }

    async fn proxy_for(base_url: String) -> (LlmApiProxy, String) {
        let proxy = LlmApiProxy::new(ProxyConfig::default()).await.unwrap();
        let session_api_key = "sk-session-otel-test".to_string();
        proxy
            .prepare_session_extended(
                session_api_key.clone(),
                vec![ExtendedProviderDefinition {
                    provider: ProviderDefinition {
                        name: "openai".to_string(),
                        base_url,
                        headers: HashMap::from([(
                            "authorization".to_string(),
                            "Bearer provider-token".to_string(),
                        )]),
                        auth_mode: AuthMode::ApiKey,
                        cloaking: false,
                        browser_backend: None,
                    },
                    alternate_credentials: Vec::new(),
                    dynamic_credential_source: None,
                }],
                vec![ModelMapping {
                    source_pattern: "gpt".to_string(),
                    provider: "openai".to_string(),
                    model: "gpt-4o".to_string(),
                }],
                "openai".to_string(),
                false,
            )
            .await
            .unwrap();
        (proxy, session_api_key)
    }

    fn chat_request(session_api_key: &str, headers: &[(&str, String)]) -> ProxyRequest {
        let mut map = HashMap::from([(
            "authorization".to_string(),
            format!("Bearer {session_api_key}"),
        )]);
        for (name, value) in headers {
            map.insert(name.to_string(), value.clone());
        }
        ProxyRequest {
            client_format: ApiFormat::OpenAI,
            mode: ProxyMode::Live,
            payload: serde_json::json!({
                "model": "gpt-4o",
                "messages": [{"role": "user", "content": "hello"}]
            }),
            headers: map,
            request_id: "otel-trace-test".to_string(),
            streaming: false,
        }
    }

    fn find<'a>(
        spans: &'a [ah_otel::proto::tonic::trace::v1::Span],
        name: &str,
    ) -> &'a ah_otel::proto::tonic::trace::v1::Span {
        spans
            .iter()
            .find(|span| span.name == name)
            .unwrap_or_else(|| panic!("no span named {name}"))
    }

    #[tokio::test]
    async fn test_w3c_traceparent_propagates_across_server_recorder_and_proxy_without_leaking_upstream()
     {
        let mut log = TestLog::new("w3c-traceparent-propagation");
        let receiver = OtlpHttpReceiver::start().await;
        let pipeline = ExportPipeline::start(ExporterSettings {
            protocol: ah_config_types::telemetry::OtelProtocol::OtlpHttp,
            endpoint: receiver.endpoint().to_string(),
            headers: Vec::new(),
            service_name: "agent-harbor".into(),
            environment: None,
            max_queue_size: 64,
            max_export_batch_size: 64,
            scheduled_delay: std::time::Duration::from_millis(50),
            export_timeout: std::time::Duration::from_secs(5),
            vendor: ah_otel::VendorProfile::Generic,
            status: None,
        })
        .unwrap();
        let emitter = TelemetryEmitter::new(
            Arc::clone(&pipeline),
            crate::secret_shielding::telemetry_shield(None),
            ContentPolicy::default(),
        );

        // Hop 1 — task executor: the campaign root and the session span, and
        // the `AH_TRACEPARENT` it exports to the recorder.
        let ids = ah_otel::SessionTraceIds::derive("root-session-0001", "child-session-0002");
        let executor_env = ids.session.env_pairs();
        log.record("executor env", &executor_env);
        emitter.emit(SpanRecord::with_context(
            "ah.campaign",
            SpanKind::Internal,
            ids.campaign.clone(),
            None,
        ));
        emitter.emit(SpanRecord::with_context(
            "ah.session",
            SpanKind::Internal,
            ids.session.clone(),
            Some(ids.campaign.span_id),
        ));

        // Hop 2 — recorder: parse the inherited value, re-export it to the
        // proxy, and derive the turn whose `ah-traceparent` the proxy sees.
        let traceparent = &executor_env.iter().find(|(k, _)| k == "AH_TRACEPARENT").unwrap().1;
        let recorder = SessionTrace::from_traceparent(traceparent, None).unwrap();
        let turn = recorder.turn(1);
        emitter.emit(SpanRecord::with_context(
            "ah.turn",
            SpanKind::Internal,
            turn.clone(),
            Some(recorder.session_context().span_id),
        ));
        let proxy_env = recorder.child_env();
        let proxy_session =
            context_from_env(&proxy_env).expect("recorder re-exports AH_TRACEPARENT");

        // Hop 3 — proxy: the real request path, with the turn's internal
        // header, an agent-native `traceparent`/`tracestate`, and an ordinary
        // agent header that must still be forwarded (the positive control).
        let (upstream, seen_headers) = spawn_header_recording_upstream().await;
        let (mut proxy, key) = proxy_for(upstream).await;
        proxy.set_telemetry(Arc::new(crate::otel::ProxyTelemetry::new(
            emitter.clone(),
            Some(proxy_session),
        )));
        let (header_name, header_value) = SessionTrace::turn_header(&turn);
        let agent_trace = "00-11111111111111111111111111111111-2222222222222222-01".to_string();
        let response = proxy
            .proxy_request(chat_request(
                &key,
                &[
                    (header_name, header_value.clone()),
                    ("ah-tracestate", "ah=internal".to_string()),
                    ("traceparent", agent_trace.clone()),
                    ("tracestate", "agent=1".to_string()),
                    ("x-agent-probe", "forwarded".to_string()),
                ],
            ))
            .await
            .unwrap();
        assert_eq!(response.status, 200);
        // Without the internal header the LLM span parents under the session.
        proxy.proxy_request(chat_request(&key, &[])).await.unwrap();
        assert!(pipeline.flush(std::time::Duration::from_secs(10)).await);

        // Negative control: the raw headers the provider received.
        let seen = seen_headers.lock().unwrap().clone();
        log.record("upstream headers", &seen);
        assert_eq!(seen.len(), 2);
        let first = &seen[0];
        assert_eq!(
            first.get("x-agent-probe").and_then(|v| v.to_str().ok()),
            Some("forwarded"),
            "agent headers are forwarded at all (else the absence below proves nothing)"
        );
        for header in [
            "ah-traceparent",
            "ah-tracestate",
            "traceparent",
            "tracestate",
        ] {
            assert!(
                first.get(header).is_none(),
                "{header} leaked upstream: {first:?}"
            );
        }
        let rendered = format!("{seen:?}");
        assert!(
            !rendered.contains(&ids.session.trace_id.to_string()),
            "trace id leaked upstream"
        );

        // Vacuity guard: one tree, one trace id, parent linkage at every hop.
        let spans = receiver.spans();
        log.record("exported spans", &spans);
        let campaign = find(&spans, "ah.campaign");
        let session = find(&spans, "ah.session");
        let turn_span = find(&spans, "ah.turn");
        let llm: Vec<_> = spans
            .iter()
            .filter(|span| span_string_attribute(span, "gen_ai.operation.name") == Some("chat"))
            .collect();
        assert_eq!(llm.len(), 2, "one gen_ai.chat span per request");
        let trace_id = ids.campaign.trace_id.to_bytes().to_vec();
        for span in [campaign, session, turn_span, llm[0], llm[1]] {
            assert_eq!(
                span.trace_id, trace_id,
                "span {} is in another trace",
                span.name
            );
        }
        assert!(campaign.parent_span_id.is_empty());
        assert_eq!(session.parent_span_id, campaign.span_id);
        assert_eq!(turn_span.parent_span_id, session.span_id);
        assert_eq!(llm[0].parent_span_id, turn_span.span_id);
        assert_eq!(llm[1].parent_span_id, session.span_id);
        assert_eq!(llm[0].name, "chat gpt-4o");
        assert_eq!(
            span_string_attribute(llm[0], "gen_ai.request.model"),
            Some("gpt-4o")
        );
        assert_eq!(
            llm[0].kind,
            ah_otel::proto::tonic::trace::v1::span::SpanKind::Client as i32
        );
        // The agent's own trace never became a parent.
        assert!(
            spans
                .iter()
                .all(|s| s.trace_id != hex::decode("11111111111111111111111111111111").unwrap())
        );
    }

    /// The proxy's half of `TraceContext::from_env`, over the environment the
    /// recorder hands its child.
    fn context_from_env(env: &[(String, String)]) -> Option<ah_otel::TraceContext> {
        ah_otel::TraceContext::from_env_lookup(|name| {
            env.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone())
        })?
        .ok()
    }
}

/// Spend circuit-breaker M3 verification (`specs/Spend-Circuit-Breakers.md`
/// §"Boundary 1"). The proxy is a real prepared session; the upstream is a
/// local TCP server that answers with a provider-shaped Anthropic SSE stream
/// and counts the requests it receives. The spend ledger is a real on-disk
/// SQLite database migrated by `ah_local_db`, read back through its own
/// `SpendLedgerStore`.
#[cfg(test)]
mod spend_turn_tests {
    use super::*;
    use crate::converters::ApiFormat;
    use crate::spend_gate::SpendSignal;
    use std::net::SocketAddr;
    use std::sync::atomic::AtomicUsize;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    const MODEL: &str = "claude-sonnet-5-5";
    const SESSION: &str = "ses-spend-turn";
    const ROLE: &str = "implementer";

    /// One Anthropic turn: 100,000 uncached input tokens (`message_start`) and
    /// 20,000 output tokens (`message_delta`). At `claude-sonnet-5-5`'s $2 and
    /// $10 per million tokens that is exactly 400,000 microdollars.
    const TURN_STREAM: &str = "event: message_start\n\
data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_spend\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-5-5\",\"content\":[],\"stop_reason\":null,\"usage\":{\"input_tokens\":100000,\"cache_read_input_tokens\":0,\"cache_creation_input_tokens\":0,\"output_tokens\":1}}}\n\n\
event: content_block_start\n\
data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n\
event: content_block_delta\n\
data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Done.\"}}\n\n\
event: content_block_stop\n\
data: {\"type\":\"content_block_stop\",\"index\":0}\n\n\
event: message_delta\n\
data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":20000}}\n\n\
event: message_stop\n\
data: {\"type\":\"message_stop\"}\n\n";

    /// A local upstream that streams [`TURN_STREAM`] for every request and
    /// counts them.
    struct SseUpstream {
        addr: SocketAddr,
        requests: Arc<AtomicUsize>,
    }

    impl SseUpstream {
        async fn start() -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind upstream");
            let addr = listener.local_addr().expect("upstream address");
            let requests = Arc::new(AtomicUsize::new(0));
            let counter = requests.clone();
            tokio::spawn(async move {
                loop {
                    let Ok((mut socket, _)) = listener.accept().await else {
                        return;
                    };
                    let counter = counter.clone();
                    tokio::spawn(async move {
                        // Read the request head, then its declared body.
                        let mut buffer = Vec::new();
                        let mut chunk = [0u8; 8192];
                        let header_end = loop {
                            let read = match socket.read(&mut chunk).await {
                                Ok(0) | Err(_) => return,
                                Ok(read) => read,
                            };
                            buffer.extend_from_slice(&chunk[..read]);
                            if let Some(at) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
                                break at + 4;
                            }
                        };
                        let head = String::from_utf8_lossy(&buffer[..header_end]).into_owned();
                        let length: usize = head
                            .lines()
                            .find_map(|line| {
                                let (name, value) = line.split_once(':')?;
                                name.eq_ignore_ascii_case("content-length")
                                    .then(|| value.trim().parse().ok())?
                            })
                            .unwrap_or(0);
                        while buffer.len() < header_end + length {
                            match socket.read(&mut chunk).await {
                                Ok(0) | Err(_) => break,
                                Ok(read) => buffer.extend_from_slice(&chunk[..read]),
                            }
                        }
                        counter.fetch_add(1, Ordering::SeqCst);
                        let response = format!(
                            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\
                             content-length: {}\r\nconnection: close\r\n\r\n{TURN_STREAM}",
                            TURN_STREAM.len()
                        );
                        let _ = socket.write_all(response.as_bytes()).await;
                        let _ = socket.shutdown().await;
                    });
                }
            });
            Self { addr, requests }
        }

        fn upstream_requests(&self) -> usize {
            self.requests.load(Ordering::SeqCst)
        }
    }

    /// A proxy session whose turns are gated by one role-per-branch USD cap of
    /// `cap_microdollars`, over a fresh ledger in `dir`. The returned database
    /// keeps the ledger open for the test's duration.
    async fn gated_session(
        dir: &std::path::Path,
        upstream: &SseUpstream,
        cap_microdollars: u64,
    ) -> (LlmApiProxy, ah_local_db::Database, String) {
        let database = ah_local_db::Database::open_sqlite_path(
            &dir.join("daemon.sqlite"),
            &ah_local_db::PoolConfig::default(),
        )
        .await
        .expect("the spend ledger database opens");
        let proxy = LlmApiProxy::new(ProxyConfig::default()).await.expect("proxy");
        let api_key = format!("sk-spend-{cap_microdollars}");
        proxy
            .prepare_session_extended(
                api_key.clone(),
                vec![ExtendedProviderDefinition {
                    provider: ProviderDefinition {
                        name: "anthropic".into(),
                        base_url: format!("http://{}", upstream.addr),
                        headers: HashMap::from([("x-api-key".into(), "sk-ant-upstream".into())]),
                        auth_mode: Default::default(),
                        cloaking: false,
                        browser_backend: None,
                    },
                    alternate_credentials: vec![],
                    dynamic_credential_source: None,
                }],
                vec![],
                "anthropic".into(),
                false,
            )
            .await
            .expect("prepare the session");
        let gate = ah_spend_gate::SpendGate::new(
            database.pool().clone(),
            Arc::new(ah_llm_cost::PriceTable::builtin().expect("the built-in price table")),
            ah_llm_cost::SpendEnforcerPolicy::default(),
            vec![ah_llm_cost::SpendLimit {
                scope_kind: ah_domain_types::spend::SpendScopeKind::Role,
                scope_id: ROLE.to_string(),
                window: ah_domain_types::spend::SpendWindowKind::PerBranch,
                usd_microdollars: Some(cap_microdollars),
                tokens: None,
                soft_warn_percent: 80,
                hard_limit_percent: 100,
            }],
            ah_local_db::SpendTurnScopes {
                org_id: "org-spend-turn".to_string(),
                team_id: None,
                campaign_id: None,
                session_id: SESSION.to_string(),
                role: ROLE.to_string(),
            },
        );
        proxy.install_session_spend_gate(&api_key, Some(gate)).await;
        (proxy, database, api_key)
    }

    /// A streaming Anthropic turn of the session `api_key`.
    fn turn(api_key: &str, request_id: &str) -> ProxyRequest {
        ProxyRequest {
            client_format: ApiFormat::Anthropic,
            mode: ProxyMode::Live,
            streaming: true,
            payload: serde_json::json!({
                "model": MODEL,
                "stream": true,
                "max_tokens": 1024,
                "messages": [{ "role": "user", "content": "run the next step" }],
            }),
            headers: HashMap::from([("x-api-key".to_string(), api_key.to_string())]),
            request_id: request_id.to_string(),
        }
    }

    /// The Spend Circuit-Breakers M3 verification: a streaming turn that
    /// pushes the role's per-branch spend past its cap streams to completion,
    /// and the next turn is refused before it reaches the upstream.
    #[tokio::test]
    async fn test_proxy_finishes_in_flight_turn_then_trips_breaker_on_next_turn() {
        // 300,000 microdollars: turn 1 costs 400,000 (133%), so it trips.
        let dir = tempfile::tempdir().expect("tempdir");
        let upstream = SseUpstream::start().await;
        let (proxy, database, api_key) = gated_session(dir.path(), &upstream, 300_000).await;

        // Turn 1 is admitted (nothing committed yet) and streams fully.
        let first = proxy
            .proxy_request(turn(&api_key, "req-turn-1"))
            .await
            .expect("turn 1 is served");
        assert_eq!(first.status, 200, "turn 1 is admitted and answered");
        let streamed = first.sse_data.as_deref().expect("turn 1 streams SSE");
        assert_eq!(
            streamed, TURN_STREAM,
            "the client receives every chunk of turn 1"
        );
        assert!(
            first.spend_signals.iter().any(|signal| matches!(
                signal,
                SpendSignal::BreakerTripped { event, .. } if event.utilization.spent == 400_000
                    && event.utilization.limit == 300_000
            )),
            "turn 1 arms the breaker: {:?}",
            first.spend_signals
        );
        assert_eq!(
            upstream.upstream_requests(),
            1,
            "turn 1 reached the upstream once"
        );

        // Turn 2 is refused before it is sent: the upstream sees no second request.
        let second = proxy
            .proxy_request(turn(&api_key, "req-turn-2"))
            .await
            .expect("turn 2 is answered");
        assert_eq!(second.status, 429, "turn 2 is refused with 429");
        assert_eq!(
            upstream.upstream_requests(),
            1,
            "turn 2 never reached the upstream"
        );
        let error = &second.payload["error"];
        assert_eq!(error["type"], "budget_circuit_breaker_tripped");
        assert_eq!(error["code"], "budget_exhausted");
        assert_eq!(error["scope"], "role:implementer");
        assert_eq!(error["window"], "per_branch");
        assert_eq!(error["unit"], "usd");
        assert_eq!(error["limit"], 0.3);
        assert_eq!(error["spent"], 0.4);
        assert_eq!(error["sessionId"], SESSION);
        // The structured body carries exactly these fields: a missing or an
        // extra field is a wire-contract change, not a detail.
        let mut keys: Vec<&str> = error
            .as_object()
            .expect("the error is a JSON object")
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "campaignId",
                "code",
                "limit",
                "message",
                "scope",
                "sessionId",
                "spent",
                "type",
                "unit",
                "window"
            ]
        );

        // The ledger holds exactly turn 1, at its exact microdollar cost.
        let store = ah_local_db::SpendLedgerStore::new(database.pool());
        let entries = store
            .session_entries("org-spend-turn", SESSION)
            .await
            .expect("the session's entries read");
        assert_eq!(entries.len(), 1, "only the admitted turn is recorded");
        assert_eq!(entries[0].turn.cost_microdollars, Some(400_000));
        assert_eq!(entries[0].turn.usage.uncached_input, 100_000);
        assert_eq!(entries[0].turn.usage.output, 20_000);
        assert_eq!(entries[0].turn.request_id, "req-turn-1");
    }

    /// Negative control: a cap above turn 1 and turn 2 combined admits both
    /// turns, and neither raises a signal.
    #[tokio::test]
    async fn test_proxy_finishes_in_flight_turn_then_trips_breaker_on_next_turn_negative_control() {
        let dir = tempfile::tempdir().expect("tempdir");
        let upstream = SseUpstream::start().await;
        let (proxy, _database, api_key) = gated_session(dir.path(), &upstream, 10_000_000).await;
        for request_id in ["req-wide-1", "req-wide-2"] {
            let response = proxy
                .proxy_request(turn(&api_key, request_id))
                .await
                .expect("the turn is served");
            assert_eq!(
                response.status, 200,
                "{request_id} is admitted under the cap"
            );
            assert!(
                response.spend_signals.is_empty(),
                "{request_id} raises no signal"
            );
        }
        assert_eq!(
            upstream.upstream_requests(),
            2,
            "both turns reached the upstream"
        );
    }
}
