// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Anthropic-compatible key check, `anthropic_compatible.key_check`
//! (`specs/Account-Onboarding.md` §"Probe-then-seal"; milestone OB7).
//!
//! A coding plan whose key is used Anthropic-compatibly but which publishes
//! no usage or balance endpoint — the Kimi Code membership
//! (`ah_subscriptions::coding_plan::KIMI_CODE`) — cannot be checked by a
//! limit collector: there is nothing to read. Asking the vendor's *other*
//! product instead is what this module exists to stop. A Kimi Code
//! membership key presented to the Kimi API Platform's balance endpoint
//! (`api.moonshot.ai`) is refused 401, which `ah accounts add` would report
//! as "this key is invalid" about a key that is perfectly valid.
//!
//! So the key is checked against the endpoint it is actually for: **one
//! minimal Messages request** to the plan's own `ANTHROPIC_BASE_URL`
//! ([`ah_subscriptions::coding_plan::AnthropicCompatibleApi`]), with the
//! plan's own model id, `max_tokens` 1 and a one-character prompt
//! ([`key_check_request_body`]).
//!
//! Like the setup-token probe ([`crate::probe`]) this spends a trace of model
//! quota, so it is deliberately **not** an [`crate::AccountLimitCollector`]:
//! the scheduler can never run it, and nothing but account onboarding calls
//! it (once, when a key is submitted, and not at all under `--no-probe`).
//!
//! What it reads is the status alone ([`verdict_for_status`]). The body is
//! drained unread and discarded, no error carries a header value, a body or
//! the key, and the check records no window: the plan's quota stays unknown,
//! which is honest, rather than being reported as a failure.

use std::time::Duration;

use crate::collector::{
    AccountRef, CollectContext, CollectError, CollectedLimits, HttpStatusClass,
};
use crate::probe::ANTHROPIC_VERSION;
use crate::schedule::parse_retry_after;

/// The Messages API path the check posts to, appended to the plan's base URL.
pub const KEY_CHECK_PATH: &str = "/v1/messages";

/// The most output the check may cause: one token.
pub const KEY_CHECK_MAX_TOKENS: u32 = 1;

/// The check's prompt: one character, so the request costs as little as a
/// Messages request can.
pub const KEY_CHECK_PROMPT: &str = ".";

/// The fixed, non-secret headers of the check: the API version every
/// Messages request names and the body's type. The key is the
/// [`AccountRef`]'s own header.
pub const KEY_CHECK_CLIENT_HEADERS: &[(&str, &str)] = &[
    ("anthropic-version", ANTHROPIC_VERSION),
    ("content-type", "application/json"),
    ("accept", "application/json"),
];

/// How long one check may take.
pub const KEY_CHECK_TIMEOUT: Duration = Duration::from_secs(30);

/// The most of the answer read before it is discarded.
pub const MAX_KEY_CHECK_BODY_BYTES: usize = 64 * 1024;

/// The [`CollectError::Transport`] code of an endpoint that serves no
/// Messages API at the plan's base URL (404/405): the base URL is wrong or
/// has moved, which says nothing about the key.
pub const NO_MESSAGES_ENDPOINT: &str = "no_messages_endpoint";

/// The smallest Messages request (<https://docs.anthropic.com/en/api/messages>)
/// naming `model`: [`KEY_CHECK_MAX_TOKENS`] and [`KEY_CHECK_PROMPT`]. It
/// carries no system prompt, no tools and no client identity — a coding
/// plan's own gateway serves its own key without them.
pub fn key_check_request_body(model: &str) -> String {
    serde_json::json!({
        "model": model,
        "max_tokens": KEY_CHECK_MAX_TOKENS,
        "messages": [{"role": "user", "content": KEY_CHECK_PROMPT}],
    })
    .to_string()
}

/// What one answer says about the key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyVerdict {
    /// The endpoint authenticated the key. It may still have refused the
    /// request for another reason; that is not the key's fault.
    Accepted,
    /// The endpoint refused the key itself. Nothing may be stored.
    Refused,
    /// Nothing was learned about the key, for the named reason.
    Inconclusive(&'static str),
}

/// The verdict an HTTP status carries, and the whole rule by which a key is
/// accepted or refused:
///
/// * **2xx** — served. Accepted.
/// * **400**, **422** — the gateway validated the request and found it
///   wanting (a model id this plan's tier does not serve, say). Validation
///   happens *after* authentication, so the key was accepted. Reporting a
///   refusal here would reject a good key over a model name.
/// * **401** — the credential was refused. The one verdict against the key.
/// * **403** — the key exists but may not use this endpoint or model. Also a
///   refusal for onboarding: a key that cannot call the plan's Messages API
///   is of no use to an agent. (The limit collectors treat 403 as
///   [`CollectError::NoUsageScope`] because a credential that cannot read
///   *usage* can still serve inference; here inference *is* what was asked.)
/// * **404**, **405** — no Messages API at this base URL
///   ([`NO_MESSAGES_ENDPOINT`]).
/// * **429** — the gateway metered the key, which it can only do after
///   recognising it. Accepted.
/// * **5xx** and anything else — inconclusive.
pub fn verdict_for_status(status: u16) -> KeyVerdict {
    match status {
        200..=299 | 429 => KeyVerdict::Accepted,
        400 | 422 => KeyVerdict::Accepted,
        401 | 403 => KeyVerdict::Refused,
        404 | 405 => KeyVerdict::Inconclusive(NO_MESSAGES_ENDPOINT),
        500..=599 => KeyVerdict::Inconclusive("status_5xx"),
        _ => KeyVerdict::Inconclusive("status_other"),
    }
}

/// The key check (module docs): one minimal Messages request to `base_url`
/// naming `model`.
#[derive(Debug, Clone)]
pub struct AnthropicCompatibleKeyCheck {
    client: reqwest::Client,
    base_url: String,
    model: String,
}

impl AnthropicCompatibleKeyCheck {
    /// The check against `base_url` (a plan's `ANTHROPIC_BASE_URL`, or a
    /// test fixture) with `model`.
    pub fn new(base_url: &str, model: &str) -> Self {
        let client = reqwest::Client::builder()
            // A redirect could carry the key to another origin.
            .redirect(reqwest::redirect::Policy::none())
            .timeout(KEY_CHECK_TIMEOUT)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            client,
            base_url: base_url.trim_end_matches('/').to_string(),
            model: model.to_string(),
        }
    }

    /// The base URL's host, for a caller that paces calls per host.
    pub fn host(&self) -> String {
        reqwest::Url::parse(&self.base_url)
            .ok()
            .and_then(|url| url.host_str().map(str::to_string))
            .unwrap_or_else(|| self.base_url.clone())
    }

    /// Check the key `account` presents.
    ///
    /// `Ok` means the endpoint accepted it; the result carries no window,
    /// because a plan with no usage endpoint states no quota. `Err` is
    /// [`CollectError::Invalid`] when the key was refused and a transport
    /// error when nothing was learned — the distinction the caller needs to
    /// decide between "do not store this" and "could not check, retry".
    pub async fn check(
        &self,
        account: &AccountRef,
        ctx: &CollectContext,
    ) -> Result<CollectedLimits, CollectError> {
        // The key may be presented either way an Anthropic-compatible
        // gateway documents (`ANTHROPIC_API_KEY` → `x-api-key`,
        // `ANTHROPIC_AUTH_TOKEN` → `authorization`); without one there is
        // nothing to check.
        if account.headers.get("x-api-key").is_none()
            && account.headers.get("authorization").is_none()
        {
            return Err(CollectError::Unsupported);
        }
        let mut request = self
            .client
            .post(format!("{}{KEY_CHECK_PATH}", self.base_url))
            .body(key_check_request_body(&self.model));
        for (name, value) in KEY_CHECK_CLIENT_HEADERS {
            request = request.header(*name, *value);
        }
        // The account's own headers (the key); one that names a fixed header
        // replaces it.
        for (name, value) in account.headers.iter() {
            if KEY_CHECK_CLIENT_HEADERS
                .iter()
                .any(|(fixed, _)| fixed.eq_ignore_ascii_case(name))
            {
                continue;
            }
            request = request.header(name, value);
        }
        let response = request.send().await.map_err(|error| {
            CollectError::transport(if error.is_timeout() {
                "timeout"
            } else {
                "connect"
            })
        })?;
        let status = response.status().as_u16();
        let retry_after = response
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| parse_retry_after(value, ctx.now_ms));
        drain_body(response).await;
        match verdict_for_status(status) {
            KeyVerdict::Accepted => Ok(CollectedLimits {
                windows: Vec::new(),
                facts: None,
                retry_after,
                // Nothing was parsed: this plan publishes no usage body.
                variant: None,
                member_drifts: Vec::new(),
            }),
            KeyVerdict::Refused => Err(CollectError::Invalid {
                status: Some(HttpStatusClass::of(status)),
            }),
            KeyVerdict::Inconclusive(code) => Err(CollectError::Transport {
                code,
                status: Some(HttpStatusClass::of(status)),
            }),
        }
    }
}

/// Read and discard at most [`MAX_KEY_CHECK_BODY_BYTES`] of `response`'s
/// body, so the connection can be reused; nothing of it is kept or logged.
async fn drain_body(mut response: reqwest::Response) {
    let mut read = 0usize;
    while read < MAX_KEY_CHECK_BODY_BYTES {
        match response.chunk().await {
            Ok(Some(chunk)) => read = read.saturating_add(chunk.len()),
            Ok(None) | Err(_) => break,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The one verdict against a key is a refusal of the credential itself.
    /// Everything else either accepts it or says nothing — the rule that
    /// keeps a valid key from being thrown away over a model name or a
    /// gateway hiccup.
    #[test]
    fn only_401_and_403_are_verdicts_against_the_key() {
        for status in [401, 403] {
            assert_eq!(verdict_for_status(status), KeyVerdict::Refused, "{status}");
        }
        for status in [200, 201, 400, 422, 429] {
            assert_eq!(verdict_for_status(status), KeyVerdict::Accepted, "{status}");
        }
        assert_eq!(
            verdict_for_status(404),
            KeyVerdict::Inconclusive(NO_MESSAGES_ENDPOINT)
        );
        assert_eq!(
            verdict_for_status(405),
            KeyVerdict::Inconclusive(NO_MESSAGES_ENDPOINT)
        );
        assert_eq!(
            verdict_for_status(503),
            KeyVerdict::Inconclusive("status_5xx")
        );
        assert_eq!(
            verdict_for_status(302),
            KeyVerdict::Inconclusive("status_other")
        );
    }

    /// The request is the smallest one there is, and names nothing but the
    /// model it was given.
    #[test]
    fn the_request_body_is_one_token_and_one_character() {
        let body: serde_json::Value =
            serde_json::from_str(&key_check_request_body("kimi-for-coding")).expect("json");
        assert_eq!(body["model"], "kimi-for-coding");
        assert_eq!(body["max_tokens"], 1);
        assert_eq!(body["messages"].as_array().expect("messages").len(), 1);
        assert_eq!(body["messages"][0]["content"], ".");
        assert!(body.get("system").is_none(), "no system prompt is sent");
        assert!(body.get("tools").is_none(), "no tools are sent");
    }

    /// The base URL is used verbatim and its host is the pacing key.
    #[test]
    fn a_trailing_slash_in_the_base_url_is_dropped() {
        let check = AnthropicCompatibleKeyCheck::new("https://api.kimi.ai/coding/", "m");
        assert_eq!(check.base_url, "https://api.kimi.ai/coding");
        assert_eq!(check.host(), "api.kimi.ai");
    }
}
