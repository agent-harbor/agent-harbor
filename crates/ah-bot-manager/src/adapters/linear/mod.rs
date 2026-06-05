// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Linear adapter for the AH `ConversationalChannel` abstraction.
//!
//! M1 of the Linear-Channel initiative: ship the [`LinearApiClient`]
//! trait, the real (`reqwest`-based) and mock implementations, the
//! HMAC-SHA256 `Linear-Signature` webhook verifier + IP-allowlist
//! defense-in-depth, the GraphQL-based issue + comments fetch, and
//! the [`crate::ConversationalChannel`] impl declaring Linear's
//! per-axis values:
//!
//! - `channel_type = "linear"`
//! - `conversation_unit = BoundedThread`
//! - `body_format = GfmMarkdown` (Linear's Markdown dialect)
//! - `mention_resolution = EventDriven` (Linear pushes only addressed
//!   events; no string-scan)
//! - `auth_model = OAuthWithRefresh { scopes }`
//! - `webhook_signature_scheme = HmacSha256 { header: "Linear-Signature" }`
//!   + an IP-allowlist defense-in-depth via [`signature::verify_source_ip`]
//! - `recommended_inbound_transport = Webhook`
//! - `attention_capability = FullReadActOnMention`
//!
//! # Linear's agent-session lifecycle
//!
//! Linear's agent-session protocol requires the bot to emit a
//! `thought` activity within 10 seconds of receiving a mention.  AH
//! satisfies this via [`ConversationalChannel::acknowledge_invocation`]:
//! the Linear impl posts a "thinking…" thought activity immediately,
//! then proceeds with the LLM round-trip.  When the round-trip
//! exceeds the user-facing "thinking" expectation, the dispatcher
//! posts periodic heartbeat thoughts (every ~10s) to keep the session
//! alive in Linear's UI.
//!
//! # SaaS-only, no per-tenant base URL
//!
//! Linear is SaaS-only.  Every install talks to
//! `https://api.linear.app/graphql`.  Tests inject wiremock via
//! [`client::RealLinearApiClient::with_base_url`].
//!
//! # Hand-rolled (not `graphql-client`)
//!
//! GraphQL is just JSON-over-HTTP.  Hand-built query strings keep the
//! crate boundary small and mirror the GitHub/GitLab adapter shape;
//! tests drive wiremock without macro-layer surgery.

pub mod client;
pub mod complexity;
pub mod events;
pub mod graphql;
pub mod signature;

#[cfg(test)]
mod tests;

pub use client::{
    DEFAULT_LINEAR_BASE_URL, LINEAR_CHANNEL_TYPE, LINEAR_OAUTH_TOKEN_URL, LinearApiClient,
    LinearCallRecord, LinearComment, LinearError, LinearIssue, LinearRefreshedToken, LinearTeam,
    LinearUser, LinearWorkspaceMembership, MockLinearApiClient, RealLinearApiClient,
};
pub use complexity::{
    ALERT_CLEAR_THRESHOLD_PCT, ALERT_THRESHOLD_PCT, COMPLEXITY_REMAINING_HEADER,
    COMPLEXITY_USED_HEADER, ComplexityWindow, DEFAULT_HOURLY_COMPLEXITY_BUDGET,
    DEFAULT_WINDOW_HOURS, LinearComplexityTracker, LinearThrottleQueue, QueuedLinearDelivery,
    THROTTLE_THRESHOLD_PCT, parse_complexity_header,
};
pub use events::{ParsedLinearEvent, parse_inbound};
pub use graphql::{build_issue_query, parse_thread_response};
pub use signature::{
    LINEAR_SIGNATURE_HEADER, REPLAY_WINDOW_SECS, SignatureError, compute_signature, linear_ips,
    verify_signature, verify_source_ip,
};
