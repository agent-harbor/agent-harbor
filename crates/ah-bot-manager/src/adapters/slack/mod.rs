// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Slack adapter for the AH `ConversationalChannel` abstraction.
//!
//! M1 of the Slack-Chat initiative: ship the `SlackApiClient` trait,
//! the real (`reqwest`-based) and mock implementations, the Events API
//! webhook envelope parser, the `X-Slack-Signature` HMAC verifier, a
//! Markdown → Block Kit renderer, and the `ConversationalChannel`
//! impl declaring Slack's per-axis values
//! (`channel_type = "slack"`, `body_format = SlackBlockKit`,
//! `webhook_signature_scheme = HmacSha256 { ... }`, `recommended_inbound_transport = Webhook`,
//! `attention_capability = FullReadActOnMention`).
//!
//! # Hand-rolled (not `slack-morphism`)
//!
//! `slack-morphism` 2.x does not expose a clean base-URL override for
//! intercepting `https://slack.com/api/*` calls from a wiremock test
//! at the type level, and the M1 wire-format surface is tiny (8
//! endpoints, each a single JSON POST or a single GET).  A
//! hand-rolled `reqwest` client is ~200 LOC, easier to test, and
//! avoids pulling in slack-morphism's heavy WebSocket / Block Kit
//! type derivation for a milestone that only sends `chat.postMessage`.
//! M4 may revisit when Socket Mode lands.
//!
//! # OAuth onboarding is M2
//!
//! `user_onboarding()` returns an `OnboardingStrategy::OAuthRedirect`
//! with a stub URL.  The actual OAuth handler (and token exchange via
//! `oauth.v2.access`) ships in M2.

pub mod block_kit;
pub mod client;
pub mod events;
pub mod signature;
pub mod socket_mode;

#[cfg(test)]
mod tests;

pub use client::{
    MockSlackApiClient, PostMessageCall, RealSlackApiClient, SLACK_CHANNEL_TYPE, SlackApiClient,
    SlackAuthTest, SlackError, SlackMessage, SlackUser,
};
pub use events::{ParsedChatKind, ParsedSlackEvent, parse_inbound};
pub use signature::{
    SLACK_REPLAY_WINDOW_SECS, SLACK_SIGNATURE_HEADER, SLACK_TIMESTAMP_HEADER, SignatureError,
    verify_signature,
};
pub use socket_mode::{
    MockSocketModeTransport, RealSocketModeTransport, SOCKET_MODE_ENVELOPE_ID_KEY, SocketModeAck,
    SocketModeTransport,
};
