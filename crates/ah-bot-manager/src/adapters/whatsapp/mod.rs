// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WhatsApp Cloud API adapter for the AH `ConversationalChannel`
//! abstraction.
//!
//! M1 of the WhatsApp-Channel initiative: ship the
//! [`WhatsAppApiClient`] trait, the real (`reqwest`-based) and mock
//! implementations, the Cloud-API webhook X-Hub-Signature-256
//! verifier, the per-recipient 24-hour session-window tracker, the
//! template-message render helper, and the
//! [`crate::ConversationalChannel`] impl declaring WhatsApp's per-axis
//! values:
//!
//! - `channel_type = "whatsapp"`
//! - `conversation_unit = SlidingWindow` (per-recipient 1:1)
//! - `body_format = Markdown` (basic `*bold*`/`_italic_`/`` `code` ``)
//! - `mention_resolution = Addressed` (every inbound from a known
//!   phone IS addressed to the bot)
//! - `auth_model = BotToken` (Meta's long-lived "permanent access
//!   token" once the App is in Live mode)
//! - `webhook_signature_scheme = HmacSha256 { header:
//!   "X-Hub-Signature-256", secret_source: OrgInstall }`
//! - `recommended_inbound_transport = Webhook`
//! - `attention_capability = FullReadActOnMention`
//! - `extract_delivery_id = None` (the wamid is extracted from the
//!   body, not headers — the webhook handler walks the JSON)
//!
//! # No "real-server" pattern here
//!
//! Email / IRC / Zulip / Matrix run their integration tests against a
//! locally-spawned real server (Mailpit / inspircd / zulip-server /
//! synapse).  Meta's Cloud API can NOT be self-hosted — it lives on
//! `graph.facebook.com`.  So tests use wiremock against a configurable
//! base URL and the M1 dispatcher path is the same one M3 uses in
//! production.

pub mod client;
pub mod events;
pub mod rate_limit;
pub mod session;
pub mod signature;
pub mod templates;

#[cfg(test)]
mod tests;

pub use client::{
    BusinessProfile, DEFAULT_WHATSAPP_BASE_URL, InteractiveButton, InteractiveListRow,
    InteractivePayload, MarkAsReadCall, MockWhatsAppApiClient, RealWhatsAppApiClient,
    SendInteractiveMessageCall, SendTemplateMessageCall, SendTextMessageCall, UploadMediaCall,
    WHATSAPP_CHANNEL_TYPE, WhatsAppApiClient, WhatsAppError, interactive_payload_to_json,
};
pub use events::{ParsedWhatsAppEvent, WhatsAppMessageKind, parse_inbound};
pub use rate_limit::{QueuedWhatsAppDelivery, WhatsAppRateLimitState, parse_retry_after};
pub use session::{DEFAULT_SESSION_WINDOW_SECS, SessionWindowTracker};
pub use signature::{
    SignatureError, WHATSAPP_SIGNATURE_HEADER, compute_signature, verify_signature,
};
pub use templates::{TemplateParameter, WhatsAppTemplate};
