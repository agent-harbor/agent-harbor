// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Zulip adapter for the AH `ConversationalChannel` abstraction.
//!
//! Zulip is the **ninth conversational-channel adapter** and the first
//! one to use a **context-aware [`crate::ConversationUnit`]**: Zulip's
//! data model is `stream:topic` — streams behave like Slack channels
//! (sliding window of recent messages), but each topic within a stream
//! is conceptually a bounded thread (the topic IS the conversation).
//! The adapter implements [`crate::ConversationalChannel::conversation_unit_for`]
//! to return [`crate::ConversationUnit::BoundedThread`] when the inbound
//! is in a topic and [`crate::ConversationUnit::SlidingWindow`] when the
//! inbound is a DM or a stream message without a topic.
//!
//! M1 of the Zulip-Channel initiative: ship the [`ZulipApiClient`]
//! trait, the real (`reqwest`-based) and mock implementations, the
//! Generic-webhook envelope parser, the topic-aware reply helper, and
//! the [`crate::ConversationalChannel`] impl declaring Zulip's per-axis
//! values:
//!
//! - `channel_type = "zulip"`
//! - `conversation_unit_for = SlidingWindow | BoundedThread` (context-aware)
//! - `body_format = Markdown` (Zulip-flavored — `@**user**` mentions,
//!   spoilers, `$$math$$`, code blocks; documented at
//!   <https://zulip.com/help/format-your-message-using-markdown>)
//! - `mention_resolution = StringMatch { bot_handle: "@**<bot>**" }`
//! - `auth_model = InstallationAuthModel::ApiKey`
//! - `webhook_signature_scheme = NoWebhook` (Zulip's Generic webhook
//!   uses URL secrets, not signature headers)
//! - `recommended_inbound_transport = Webhook` (M1) / `LongPoll` (M3)
//! - `attention_capability = FullReadActOnMention`
//! - `extract_delivery_id = None` (the message id lives in the body at
//!   `value.message.id`; the webhook handler parses it)
//!
//! # Per-realm base URL
//!
//! Every install carries a `platform_base_url` (Cloud installs use
//! `https://<org>.zulipchat.com`; self-hosted installs use their own
//! URL).  This is required from day one — distinct from Slack, where
//! `slack.com` is the only base URL.  The per-call URL prefix is
//! resolved from `install.platform_base_url` (or
//! `install.extra["platform_base_url"]` for the unit-tests fixture).
//!
//! # Test-infrastructure trade-off: wiremock instead of real Zulip
//!
//! The Zulip-Channel spec proposes spinning up a real Zulip subprocess
//! (docker image `zulip/docker-zulip` or the upstream development
//! tarball) for the M1 integration tests.  After scoping that, we
//! deliberately depart from the spec on this point and use [`wiremock`]
//! to substitute for Zulip's REST endpoints:
//!
//! - The Zulip docker image is ~2 GB and takes 5+ minutes to start; that
//!   is unrealistic for routine CI test runs (the cargo-nextest test
//!   suite must complete in minutes, not hours).
//! - Zulip's REST surface is straightforward HTTPS JSON.  Wiremock
//!   stands in for `<realm>/api/v1/*` faithfully — the same precedent
//!   we use for Slack (M1), GitHub (M1), GitLab (M1), Linear (M1), and
//!   WhatsApp (M1).
//! - M3's "production cutover canary" deliverable exercises a real
//!   Zulip realm via the `docs/operations/zulip-cutover.md` manual
//!   runbook.  That covers the "did we actually wire to real Zulip"
//!   question that real-server testing was meant to defend.
//!
//! Functionally, wiremock-against-Zulip-REST is equivalent to
//! wiremock-against-Slack-REST: both are HTTPS JSON request/response
//! pairs with documented endpoints.  We keep [`MockZulipApiClient`] for
//! adapter-unit-test convenience (recording the outbox) but the
//! integration tests in `crates/ah-rest-server/tests/zulip_m1.rs` use
//! [`RealZulipApiClient::with_base_url(wiremock_uri())`] so the entire
//! HTTP path (URL composition, Basic-auth header, JSON body shape,
//! response parsing) is exercised end-to-end.

pub mod client;
pub mod events;
pub mod topic;

#[cfg(test)]
mod tests;

pub use client::{
    DEFAULT_ZULIP_BASE_URL, EventQueueRegistration, MockZulipApiClient, RealZulipApiClient,
    SendStreamMessageCall, SendDmMessageCall, ZULIP_CHANNEL_TYPE, ZulipApiClient, ZulipError,
    ZulipEvent, ZulipMessage, ZulipStream, ZulipTopic, ZulipUser,
};
pub use events::{ParsedZulipChatKind, ParsedZulipEvent, parse_inbound};
pub use topic::{render_mention, render_spoiler_block, render_code_block};
