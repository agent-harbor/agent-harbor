// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! IRC adapter for the AH `ConversationalChannel` abstraction.
//!
//! M1 of the IRC-Channel initiative: ship the [`IrcApiClient`] trait,
//! a real (`tokio::net::TcpStream`-based) implementation, a hand-rolled
//! RFC 1459 / IRCv3 line parser, SASL PLAIN authentication, and the
//! [`crate::ConversationalChannel`] impl declaring IRC's per-axis
//! values:
//!
//! - `channel_type = "irc"`
//! - `conversation_unit = SlidingWindow`
//! - `body_format = PlainText` (IRC has no markdown; mIRC colour codes
//!   are a hack)
//! - `mention_resolution = StringMatch { bot_handle }` (set per-install
//!   at runtime by the dispatcher)
//! - `auth_model = Credentials` (SASL PLAIN nick + password)
//! - `webhook_signature_scheme = NoWebhook` (IRC has no webhook
//!   surface; the supervisor owns the persistent TCP connection)
//! - `recommended_inbound_transport = IrcGateway` (NEW VARIANT —
//!   the fifth `InboundTransport` class)
//! - `attention_capability = FullReadActOnMention`
//!
//! ## Why hand-rolled IRC parsing
//!
//! The `irc-proto` crate exists but its tokio bridge is awkward (heavy
//! state machine + per-line allocations).  The IRC line format is
//! tiny — three small parser passes (tags, prefix, command+params).
//! Hand-rolling it lets the M1 cut be ~200 LOC of straightforward
//! code with an exact match for the IRCv3 message-tags escape table.
//!
//! ## Real-server testing with ergo
//!
//! Like Email-Channel M1's Mailpit pattern, the M1 integration tests
//! run against a REAL `ergo` IRC server subprocess — there is NO
//! `MockIrcApiClient`.  The `ErgoFixture` test helper lives in
//! `crates/ah-rest-server/tests/irc_fixtures/`.

pub mod client;
pub mod flood;
pub mod protocol;
pub mod sasl;

#[cfg(test)]
mod tests;

pub use client::{
    IRC_CHANNEL_TYPE, IrcApiClient, IrcConnection, IrcError, IrcEvent, RealIrcApiClient,
    RealIrcConnection,
};
pub use flood::{
    DEFAULT_IRC_FLOOD_BURST, DEFAULT_IRC_FLOOD_RATE_PER_SEC, IrcFloodLimiter, TokenBucket,
};
pub use protocol::IrcMessage;
pub use sasl::build_sasl_plain_payload;
