// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cache routing: carry a Codex thread's affinity through the pool to the
//! provider, so pooled calls hit the prompt cache as often as direct ones.
//!
//! The ChatGPT Codex backend derives prompt-cache affinity from the `session-id`
//! request header, and pins the follow-up calls of one turn to the server that
//! answered its first call through an `x-codex-turn-state` token returned on
//! that first reply. The client echoes the token until the turn ends. See
//! `build_session_headers` and `build_responses_headers` in Codex 0.154:
//! <https://github.com/openai/codex/blob/rust-v0.154.0/codex-rs/codex-api/src/requests/headers.rs>
//! <https://github.com/openai/codex/blob/rust-v0.154.0/codex-rs/core/src/client.rs>
//!
//! Before this module the pool forwarded neither, and the holder sent a fresh
//! random session on every call. Direct sessions read 97% of their input from
//! the cache; pooled ones read 58%, re-processing long prompts from scratch.
//!
//! Only headers with a fixed, validated shape cross the pool. Turn state is
//! additionally scoped to the account that issued it: a token from one
//! subscription is never presented to another, because it names a server in
//! the first account's routing and would mean nothing, or worse, elsewhere.
//! Keeping a thread on one account between calls is placement's job; this
//! module only stops the affinity from being lost on the way through.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::http::{HeaderMap, HeaderName, HeaderValue};
use sha2::{Digest, Sha256};

/// The sticky-routing token a provider returns and the client echoes.
pub(super) const TURN_STATE: &str = "x-codex-turn-state";

/// Codex's per-turn metadata. It carries the client installation ID, which
/// identifies the borrower's machine, so it only goes to the member's own
/// account, like the `client_metadata` body field it duplicates.
const TURN_METADATA: &str = "x-codex-turn-metadata";

/// Largest turn-state token relayed in either direction.
const MAX_TURN_STATE_BYTES: usize = 4096;

/// Marks a handle issued by this pool, so a raw or foreign value is
/// recognisable and dropped rather than forwarded.
const TURN_STATE_PREFIX: &str = "ahpool1.";

/// What a relayed header value may contain.
#[derive(Clone, Copy)]
enum Shape {
    /// Session, thread and request IDs: UUIDs, or `source:parent` cache keys.
    Identifier,
    /// Comma-separated feature keys.
    FeatureList,
    /// A bare `true` or `false`.
    Flag,
    /// A compact JSON object.
    Json,
}

/// Client request headers that route or describe a call, and their shapes.
/// Everything else the client sends stays at the pool.
const ROUTING_HEADERS: [(&str, Shape); 8] = [
    ("session-id", Shape::Identifier),
    ("thread-id", Shape::Identifier),
    ("x-client-request-id", Shape::Identifier),
    ("x-codex-window-id", Shape::Identifier),
    ("x-openai-subagent", Shape::Identifier),
    ("x-codex-beta-features", Shape::FeatureList),
    ("x-openai-internal-codex-responses-lite", Shape::Flag),
    (TURN_METADATA, Shape::Json),
];

fn conforms(value: &str, shape: Shape) -> bool {
    match shape {
        Shape::Identifier => {
            (1..=160).contains(&value.len())
                && value.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_:.".contains(&b))
        }
        Shape::FeatureList => {
            value.len() <= 512
                && value.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_,.".contains(&b))
        }
        Shape::Flag => matches!(value, "true" | "false"),
        Shape::Json => {
            value.len() <= 4096
                && value.starts_with('{')
                && value.bytes().all(|b| (0x20..0x7f).contains(&b))
                && serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(value).is_ok()
        }
    }
}

/// Routing headers from `client` that may travel to an account.
///
/// `borrowed` drops what identifies the borrower's machine. The session and
/// thread IDs still travel: the same thread ID is already in the body as
/// `prompt_cache_key`, and without it a borrowed call loses its cache too.
pub(super) fn forwarded_headers(client: &HeaderMap, borrowed: bool) -> HeaderMap {
    let mut forwarded = HeaderMap::new();
    for (name, shape) in ROUTING_HEADERS {
        if borrowed && name == TURN_METADATA {
            continue;
        }
        let Some(value) = client.get(name) else {
            continue;
        };
        if value.to_str().is_ok_and(|text| conforms(text, shape)) {
            forwarded.insert(HeaderName::from_static(name), value.clone());
        }
    }
    forwarded
}

fn identifier<'a>(client: &'a HeaderMap, name: &str) -> Option<&'a str> {
    client
        .get(name)
        .and_then(|value| value.to_str().ok())
        .filter(|text| conforms(text, Shape::Identifier))
}

/// The client's session ID, when it has a valid one.
pub(super) fn session_id(client: &HeaderMap) -> Option<&str> {
    identifier(client, "session-id")
}

/// The client's thread ID, when it has a valid one. A sub-agent has its own.
pub(super) fn thread_id(client: &HeaderMap) -> Option<&str> {
    identifier(client, "thread-id")
}

/// The routing hint Codex itself sends to the ChatGPT Codex backend:
/// `model=<model>` plus `;tier=<service tier>` when one is set, built as in
/// `build_routing_hint_header` in Codex 0.154. Codex omits it for a custom
/// provider, so the holder, which does speak to that backend, adds it.
pub(super) fn routing_hint(request: &serde_json::Value) -> Option<HeaderValue> {
    let plain = |text: &str| {
        (1..=64).contains(&text.len())
            && text.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    };
    let model = request.get("model")?.as_str().filter(|m| plain(m))?;
    let hint = match request.get("service_tier").and_then(serde_json::Value::as_str) {
        Some(tier) if plain(tier) => format!("model={model};tier={tier}"),
        _ => format!("model={model}"),
    };
    HeaderValue::from_str(&hint).ok()
}

/// A provider's turn-state token, if it is safe to relay at all.
pub(super) fn relayable_turn_state(headers: &HeaderMap) -> Option<HeaderValue> {
    let value = headers.get(TURN_STATE)?;
    let text = value.to_str().ok()?;
    let plain = !text.is_empty()
        && text.len() <= MAX_TURN_STATE_BYTES
        && text.bytes().all(|b| (0x21..0x7f).contains(&b));
    plain.then(|| value.clone())
}

/// Binds turn-state tokens to the account that issued them.
///
/// The client never sees a provider's token. It receives an opaque handle, and
/// the pool keeps which account issued the token behind it, so a borrower
/// learns nothing about a donor's routing and a token is only ever presented
/// to its own account. Tokens live for one turn, so the table is small and a
/// restart that empties it costs at most one call's stickiness.
pub(super) struct TurnStateScope {
    issued: Mutex<IssuedTokens>,
}

#[derive(Default)]
struct IssuedTokens {
    by_handle: HashMap<String, Issued>,
    /// The handle already given out for an (account, token) pair, since a
    /// provider may repeat the same token on every reply of a turn.
    by_token: HashMap<[u8; 32], String>,
    order: VecDeque<String>,
}

struct Issued {
    account_id: String,
    token: HeaderValue,
    key: [u8; 32],
    at: Instant,
}

/// Handles outstanding at once; the oldest are forgotten first.
const MAX_TURN_STATES: usize = 8192;

/// Far longer than any turn, short enough that the table stays small.
const TURN_STATE_LIFETIME: Duration = Duration::from_secs(3600);

impl TurnStateScope {
    pub(super) fn new() -> Self {
        Self {
            issued: Mutex::new(IssuedTokens::default()),
        }
    }

    /// The handle to give the client for a token `account_id` returned.
    pub(super) fn wrap(&self, account_id: &str, token: &HeaderValue) -> Option<HeaderValue> {
        let key: [u8; 32] = Sha256::new()
            .chain_update(account_id.as_bytes())
            .chain_update([0])
            .chain_update(token.as_bytes())
            .finalize()
            .into();
        let mut issued = self.issued.lock().ok()?;
        issued.forget_expired();
        if let Some(handle) = issued.by_token.get(&key) {
            return HeaderValue::from_str(handle).ok();
        }
        while issued.by_handle.len() >= MAX_TURN_STATES {
            issued.forget_oldest();
        }
        let handle = format!("{TURN_STATE_PREFIX}{}", uuid::Uuid::new_v4().simple());
        issued.by_token.insert(key, handle.clone());
        issued.order.push_back(handle.clone());
        issued.by_handle.insert(
            handle.clone(),
            Issued {
                account_id: account_id.to_owned(),
                token: token.clone(),
                key,
                at: Instant::now(),
            },
        );
        HeaderValue::from_str(&handle).ok()
    }

    /// The token to present to `account_id`, only if that account issued it.
    pub(super) fn unwrap(&self, account_id: &str, client: &HeaderMap) -> Option<HeaderValue> {
        let handle = client.get(TURN_STATE)?.to_str().ok()?;
        if !handle.starts_with(TURN_STATE_PREFIX) {
            return None;
        }
        let issued = self.issued.lock().ok()?;
        let entry = issued.by_handle.get(handle)?;
        (entry.account_id == account_id && entry.at.elapsed() < TURN_STATE_LIFETIME)
            .then(|| entry.token.clone())
    }
}

impl IssuedTokens {
    fn forget_expired(&mut self) {
        while let Some(handle) = self.order.front() {
            match self.by_handle.get(handle) {
                Some(entry) if entry.at.elapsed() < TURN_STATE_LIFETIME => break,
                _ => self.forget_oldest(),
            }
        }
    }

    fn forget_oldest(&mut self) {
        if let Some(handle) = self.order.pop_front() {
            if let Some(entry) = self.by_handle.remove(&handle) {
                self.by_token.remove(&entry.key);
            }
        }
    }
}
