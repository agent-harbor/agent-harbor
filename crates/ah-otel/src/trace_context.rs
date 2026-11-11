// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! W3C Trace Context: identifiers, `traceparent` parsing and formatting, and
//! the propagation conventions Agent Harbor uses between its processes.
//!
//! Standard: <https://www.w3.org/TR/trace-context/> (§3.2 `traceparent`,
//! §3.3 `tracestate`).
//!
//! Propagation (spec `specs/OpenTelemetry-Observability-Export.md`
//! § "W3C Trace Context Propagation Across Process Boundaries"):
//!
//! - the task executor derives the session's context with
//!   [`SessionTraceIds::derive`] and exports it to the recorder as
//!   [`AH_TRACEPARENT_ENV`];
//! - the recorder and `llm-api-proxy` read it back with
//!   [`TraceContext::from_env`];
//! - a per-request context reaches the proxy in the [`AH_TRACEPARENT_HEADER`]
//!   request header, and every trace-context header
//!   ([`is_trace_context_header`]) is stripped before the request leaves for
//!   the LLM provider.

use std::fmt;

use sha2::{Digest, Sha256};

/// Environment variable carrying a session's `traceparent` from the task
/// executor to the recorder and the proxy.
pub const AH_TRACEPARENT_ENV: &str = "AH_TRACEPARENT";
/// Environment variable carrying the session's `tracestate`, when any.
pub const AH_TRACESTATE_ENV: &str = "AH_TRACESTATE";
/// Agent Harbor's internal request header carrying a `traceparent` to the
/// proxy. Consumed by the proxy and never forwarded upstream.
pub const AH_TRACEPARENT_HEADER: &str = "ah-traceparent";
/// Internal companion of [`AH_TRACEPARENT_HEADER`] for `tracestate`.
pub const AH_TRACESTATE_HEADER: &str = "ah-tracestate";
/// The standard W3C header (§3.2).
pub const TRACEPARENT_HEADER: &str = "traceparent";
/// The standard W3C header (§3.3).
pub const TRACESTATE_HEADER: &str = "tracestate";

/// Maximum `tracestate` length kept (W3C §3.3.1.1 lets a vendor truncate
/// beyond 512 characters).
const MAX_TRACESTATE_LEN: usize = 512;

/// Whether `name` is a trace-context request header — Agent Harbor's internal
/// pair or the standard W3C pair — that must never reach an upstream LLM
/// provider. Case-insensitive, as HTTP field names are (RFC 9110 § 5.1).
pub fn is_trace_context_header(name: &str) -> bool {
    [
        AH_TRACEPARENT_HEADER,
        AH_TRACESTATE_HEADER,
        TRACEPARENT_HEADER,
        TRACESTATE_HEADER,
    ]
    .iter()
    .any(|header| header.eq_ignore_ascii_case(name))
}

/// A 16-byte W3C `trace-id`. Never all zeroes.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct TraceId([u8; 16]);

/// An 8-byte W3C `parent-id` / OTLP `span_id`. Never all zeroes.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct SpanId([u8; 8]);

impl TraceId {
    /// A random trace id (W3C §3.2.2.3 recommends random generation).
    pub fn random() -> Self {
        loop {
            let bytes: [u8; 16] = rand::random();
            if bytes != [0; 16] {
                return Self(bytes);
            }
        }
    }

    /// Wrap raw bytes; `None` for the invalid all-zero id.
    pub fn from_bytes(bytes: [u8; 16]) -> Option<Self> {
        (bytes != [0; 16]).then_some(Self(bytes))
    }

    /// The raw bytes, as OTLP's `trace_id` field carries them.
    pub fn to_bytes(self) -> [u8; 16] {
        self.0
    }
}

impl SpanId {
    /// A random span id.
    pub fn random() -> Self {
        loop {
            let bytes: [u8; 8] = rand::random();
            if bytes != [0; 8] {
                return Self(bytes);
            }
        }
    }

    /// Wrap raw bytes; `None` for the invalid all-zero id.
    pub fn from_bytes(bytes: [u8; 8]) -> Option<Self> {
        (bytes != [0; 8]).then_some(Self(bytes))
    }

    /// The raw bytes, as OTLP's `span_id` field carries them.
    pub fn to_bytes(self) -> [u8; 8] {
        self.0
    }
}

impl fmt::Display for TraceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&hex::encode(self.0))
    }
}

impl fmt::Debug for TraceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "TraceId({self})")
    }
}

impl fmt::Display for SpanId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&hex::encode(self.0))
    }
}

impl fmt::Debug for SpanId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SpanId({self})")
    }
}

/// Why a `traceparent` value was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TraceparentError {
    /// Wrong overall shape (field count, lengths, separators).
    #[error("malformed traceparent: {0}")]
    Malformed(&'static str),
    /// A field is not lowercase hexadecimal.
    #[error("traceparent field is not lowercase hex: {0}")]
    NotLowercaseHex(&'static str),
    /// Version `ff` is forbidden (W3C §3.2.2.1).
    #[error("traceparent version ff is invalid")]
    ForbiddenVersion,
    /// All-zero `trace-id` (§3.2.2.3).
    #[error("traceparent trace-id is all zeroes")]
    ZeroTraceId,
    /// All-zero `parent-id` (§3.2.2.4).
    #[error("traceparent parent-id is all zeroes")]
    ZeroParentId,
}

/// The context of one span: its trace, its own span id, its sampling flags,
/// and the opaque vendor `tracestate`.
///
/// Serialized as a `traceparent`, `span_id` is the W3C `parent-id` field: the
/// span a receiver's new spans become children of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceContext {
    /// The trace this span belongs to.
    pub trace_id: TraceId,
    /// This span's id.
    pub span_id: SpanId,
    /// `trace-flags` (bit 0: sampled).
    pub flags: u8,
    /// Opaque `tracestate`, carried through unchanged.
    pub trace_state: Option<String>,
}

/// `trace-flags` bit 0 (W3C §3.2.2.5.1).
pub const FLAG_SAMPLED: u8 = 0x01;

fn decode_lower_hex<const N: usize>(
    text: &str,
    field: &'static str,
) -> Result<[u8; N], TraceparentError> {
    if text.len() != N * 2 {
        return Err(TraceparentError::Malformed(field));
    }
    if !text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return Err(TraceparentError::NotLowercaseHex(field));
    }
    let mut out = [0u8; N];
    hex::decode_to_slice(text, &mut out).map_err(|_| TraceparentError::Malformed(field))?;
    Ok(out)
}

impl TraceContext {
    /// A new root context: a fresh trace and span, sampled.
    pub fn new_root() -> Self {
        Self {
            trace_id: TraceId::random(),
            span_id: SpanId::random(),
            flags: FLAG_SAMPLED,
            trace_state: None,
        }
    }

    /// A context for a new child span of `self`: same trace, flags and
    /// `tracestate`, fresh span id.
    pub fn child(&self) -> Self {
        Self {
            span_id: SpanId::random(),
            ..self.clone()
        }
    }

    /// Whether the sampled flag is set.
    pub fn is_sampled(&self) -> bool {
        self.flags & FLAG_SAMPLED != 0
    }

    /// Parse a `traceparent` value (W3C §3.2), with an optional `tracestate`.
    ///
    /// Version `00` must be exactly `00-<32 hex>-<16 hex>-<2 hex>`. A higher
    /// version is parsed for its first four fields as §3.2.4 requires of a
    /// receiver, provided anything after them starts with `-`. Leading and
    /// trailing whitespace is tolerated (§3.2: "OWS").
    pub fn parse(traceparent: &str, tracestate: Option<&str>) -> Result<Self, TraceparentError> {
        let value = traceparent.trim();
        if value.len() < 55 {
            return Err(TraceparentError::Malformed("too short"));
        }
        let version: [u8; 1] = decode_lower_hex(&value[0..2], "version")?;
        if version[0] == 0xff {
            return Err(TraceparentError::ForbiddenVersion);
        }
        if version[0] == 0x00 && value.len() != 55 {
            return Err(TraceparentError::Malformed(
                "version 00 must be 55 characters",
            ));
        }
        if value.len() > 55 && value.as_bytes()[55] != b'-' {
            return Err(TraceparentError::Malformed(
                "unexpected data after trace-flags",
            ));
        }
        let bytes = value.as_bytes();
        if bytes[2] != b'-' || bytes[35] != b'-' || bytes[52] != b'-' {
            return Err(TraceparentError::Malformed("separators"));
        }
        let trace_id = decode_lower_hex::<16>(&value[3..35], "trace-id")?;
        let span_id = decode_lower_hex::<8>(&value[36..52], "parent-id")?;
        let flags: [u8; 1] = decode_lower_hex(&value[53..55], "trace-flags")?;
        let trace_id = TraceId::from_bytes(trace_id).ok_or(TraceparentError::ZeroTraceId)?;
        let span_id = SpanId::from_bytes(span_id).ok_or(TraceparentError::ZeroParentId)?;
        let trace_state = tracestate
            .map(str::trim)
            .filter(|state| {
                !state.is_empty()
                    && state.len() <= MAX_TRACESTATE_LEN
                    && state.bytes().all(|b| (0x20..0x7f).contains(&b))
            })
            .map(str::to_string);
        Ok(Self {
            trace_id,
            span_id,
            // A receiver of a higher version only interprets the bits it knows.
            flags: if version[0] == 0 {
                flags[0]
            } else {
                flags[0] & FLAG_SAMPLED
            },
            trace_state,
        })
    }

    /// Format as a version-00 `traceparent`.
    pub fn to_traceparent(&self) -> String {
        format!("00-{}-{}-{:02x}", self.trace_id, self.span_id, self.flags)
    }

    /// Read [`AH_TRACEPARENT_ENV`] (and [`AH_TRACESTATE_ENV`]) from this
    /// process's environment.
    ///
    /// `None` when unset; `Some(Err)` when set but invalid, so the caller can
    /// log the refusal and drop the value rather than propagate garbage.
    pub fn from_env() -> Option<Result<Self, TraceparentError>> {
        Self::from_env_lookup(|name| std::env::var(name).ok())
    }

    /// [`Self::from_env`] over an arbitrary lookup, for callers that hold an
    /// environment map rather than the process environment.
    pub fn from_env_lookup(
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Option<Result<Self, TraceparentError>> {
        let parent = lookup(AH_TRACEPARENT_ENV)?;
        let state = lookup(AH_TRACESTATE_ENV);
        Some(Self::parse(&parent, state.as_deref()))
    }

    /// Read the internal [`AH_TRACEPARENT_HEADER`] (and its `tracestate`
    /// companion) from a request's headers, matched case-insensitively.
    ///
    /// Only the internal header is honoured: a bare `traceparent` belongs to
    /// the agent's own tracing, not to Agent Harbor's trace tree.
    pub fn from_internal_headers<'a>(
        headers: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> Option<Result<Self, TraceparentError>> {
        let mut parent = None;
        let mut state = None;
        for (name, value) in headers {
            if name.eq_ignore_ascii_case(AH_TRACEPARENT_HEADER) {
                parent = Some(value);
            } else if name.eq_ignore_ascii_case(AH_TRACESTATE_HEADER) {
                state = Some(value);
            }
        }
        parent.map(|parent| Self::parse(parent, state))
    }

    /// The environment entries that hand this context to a child process.
    pub fn env_pairs(&self) -> Vec<(String, String)> {
        let mut pairs = vec![(AH_TRACEPARENT_ENV.to_string(), self.to_traceparent())];
        if let Some(state) = &self.trace_state {
            pairs.push((AH_TRACESTATE_ENV.to_string(), state.clone()));
        }
        pairs
    }
}

/// SHA-256 of `domain || 0 || parts...` (each part NUL-terminated), used to
/// derive stable identifiers from Agent Harbor ids.
fn derive_digest(domain: &str, parts: &[&str]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(domain.as_bytes());
    hasher.update([0]);
    for part in parts {
        hasher.update(part.as_bytes());
        hasher.update([0]);
    }
    hasher.finalize().into()
}

impl TraceId {
    /// The trace id of the campaign keyed by `campaign_key`.
    ///
    /// Derived (SHA-256, truncated to 16 bytes) rather than random, so every
    /// launch of every session of one campaign — including a relaunch after a
    /// daemon restart and a sub-session spawned hours later — lands in the same
    /// trace without the id having to be stored. Campaign keys are random
    /// UUIDs/ULIDs, so the derived id remains unpredictable to anyone who does
    /// not know the key, which is what W3C §3.2.2.3's randomness advice is for.
    pub fn for_campaign(campaign_key: &str) -> Self {
        let digest = derive_digest("ah.otel.trace", &[campaign_key]);
        let mut bytes = [0u8; 16];
        bytes.copy_from_slice(&digest[..16]);
        // An all-zero truncated digest is astronomically unlikely; fall back
        // to a fixed non-zero byte rather than an invalid id.
        Self::from_bytes(bytes).unwrap_or(Self([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]))
    }
}

impl SpanId {
    /// The span id of the `kind` span keyed by `key` (e.g. `"session"`,
    /// session id). Derived for the same reason as [`TraceId::for_campaign`].
    pub fn derived(kind: &str, key: &str) -> Self {
        let digest = derive_digest("ah.otel.span", &[kind, key]);
        let mut bytes = [0u8; 8];
        bytes.copy_from_slice(&digest[..8]);
        Self::from_bytes(bytes).unwrap_or(Self([0, 0, 0, 0, 0, 0, 0, 1]))
    }
}

/// The trace identifiers of one session launch: the campaign root span and
/// the session span beneath it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionTraceIds {
    /// The `ah.campaign` root span's context.
    pub campaign: TraceContext,
    /// The `ah.session` span's context (a child of `campaign`). Its
    /// `traceparent` is what [`AH_TRACEPARENT_ENV`] carries.
    pub session: TraceContext,
}

impl SessionTraceIds {
    /// Derive the identifiers of session `session_id` in the campaign keyed
    /// by `campaign_key` (the root session of the spawn DAG).
    pub fn derive(campaign_key: &str, session_id: &str) -> Self {
        let trace_id = TraceId::for_campaign(campaign_key);
        let campaign = TraceContext {
            trace_id,
            span_id: SpanId::derived("campaign", campaign_key),
            flags: FLAG_SAMPLED,
            trace_state: None,
        };
        let session = TraceContext {
            span_id: SpanId::derived("session", session_id),
            ..campaign.clone()
        };
        Self { campaign, session }
    }
}

#[cfg(test)]
mod tests {
    //! No mocks: pure parsing against the W3C examples.
    use super::*;

    const EXAMPLE: &str = "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01";

    #[test]
    fn parses_and_round_trips_the_w3c_example() {
        let ctx = TraceContext::parse(EXAMPLE, Some(" congo=t61rcWkgMzE ")).unwrap();
        assert_eq!(ctx.trace_id.to_string(), "0af7651916cd43dd8448eb211c80319c");
        assert_eq!(ctx.span_id.to_string(), "b7ad6b7169203331");
        assert!(ctx.is_sampled());
        assert_eq!(ctx.trace_state.as_deref(), Some("congo=t61rcWkgMzE"));
        assert_eq!(ctx.to_traceparent(), EXAMPLE);
    }

    #[test]
    fn rejects_invalid_values() {
        let cases = [
            ("", "short"),
            (
                "ff-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01",
                "ff",
            ),
            (
                "00-0AF7651916CD43DD8448EB211C80319C-b7ad6b7169203331-01",
                "upper",
            ),
            (
                "00-00000000000000000000000000000000-b7ad6b7169203331-01",
                "zero trace",
            ),
            (
                "00-0af7651916cd43dd8448eb211c80319c-0000000000000000-01",
                "zero span",
            ),
            (
                "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01-x",
                "00 too long",
            ),
            (
                "00_0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01",
                "separator",
            ),
            (
                "01-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01x",
                "future junk",
            ),
        ];
        for (value, label) in cases {
            assert!(
                TraceContext::parse(value, None).is_err(),
                "{label}: {value}"
            );
        }
    }

    #[test]
    fn accepts_a_future_version_with_extra_fields() {
        let ctx = TraceContext::parse(
            "cc-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-09-what-the-future-holds",
            None,
        )
        .unwrap();
        assert_eq!(ctx.flags, FLAG_SAMPLED);
    }

    #[test]
    fn derived_session_ids_are_stable_and_share_the_campaign_trace() {
        let a = SessionTraceIds::derive("root-session", "root-session");
        let b = SessionTraceIds::derive("root-session", "child-session");
        assert_eq!(a, SessionTraceIds::derive("root-session", "root-session"));
        assert_eq!(a.campaign.trace_id, b.campaign.trace_id);
        assert_eq!(a.campaign.span_id, b.campaign.span_id);
        assert_ne!(a.session.span_id, b.session.span_id);
        assert_ne!(
            a.campaign.trace_id,
            SessionTraceIds::derive("other", "root-session").campaign.trace_id
        );
        let child = a.session.child();
        assert_eq!(child.trace_id, a.session.trace_id);
        assert_ne!(child.span_id, a.session.span_id);
    }

    #[test]
    fn env_and_header_lookups() {
        let ctx = TraceContext::parse(EXAMPLE, Some("k=v")).unwrap();
        let pairs = ctx.env_pairs();
        let lookup = |name: &str| pairs.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone());
        assert_eq!(TraceContext::from_env_lookup(lookup).unwrap().unwrap(), ctx);
        assert!(TraceContext::from_env_lookup(|_| None).is_none());

        let headers = [("Traceparent", "garbage"), ("AH-TraceParent", EXAMPLE)];
        let parsed = TraceContext::from_internal_headers(headers.iter().copied());
        assert_eq!(parsed.unwrap().unwrap().span_id, ctx.span_id);
        let only_w3c = [("traceparent", EXAMPLE)];
        assert!(TraceContext::from_internal_headers(only_w3c.iter().copied()).is_none());

        for header in [
            "ah-traceparent",
            "AH-TRACESTATE",
            "traceparent",
            "TraceState",
        ] {
            assert!(is_trace_context_header(header));
        }
        assert!(!is_trace_context_header("x-request-id"));
    }
}
