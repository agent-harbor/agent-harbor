// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Matrix adapter for the AH [`crate::ConversationalChannel`] abstraction.
//!
//! Matrix is the **tenth conversational-channel adapter** and the
//! **first federated** one.  The trait, schema and dispatcher all apply
//! unchanged; Matrix introduces two integration considerations:
//!
//! 1. Per-tenant homeserver base URL (like GitLab self-hosted).  Each
//!    install carries a `platform_base_url` (e.g. `https://matrix.org`,
//!    `http://127.0.0.1:8008` in tests).
//! 2. Federated identity.  A user mxid (`@alice:matrix.org`) is
//!    homeserver-qualified; cross-homeserver users are first-class.
//!
//! M1 of the Matrix-Channel initiative: ship the [`MatrixApiClient`]
//! trait, the real (`reqwest`-based) implementation, the `/sync`
//! response parser, the mention detector, and the
//! [`crate::ConversationalChannel`] impl declaring Matrix's per-axis
//! values:
//!
//! - `channel_type = "matrix"`
//! - `conversation_unit = SlidingWindow`
//! - `body_format = MatrixMessage` (NEW VARIANT — `m.room.message`
//!   events with plain-text `body` plus an optional HTML
//!   `formatted_body`)
//! - `mention_resolution = StructuredField { field_path =
//!   "content.m.mentions.user_ids" }` (the per-message
//!   `m.mentions` property)
//! - `auth_model = AccessToken` (NEW VARIANT — Matrix access tokens are
//!   long-lived per-device bearer tokens)
//! - `webhook_signature_scheme = NoWebhook` (Matrix uses long-poll
//!   `/sync`, not webhooks)
//! - `recommended_inbound_transport = LongPoll`
//! - `attention_capability = FullReadActOnMention`
//!
//! ## Real-server testing with dendrite
//!
//! Like Email-Channel M1's Mailpit pattern and IRC-Channel M1's ergo
//! pattern, the M1 integration tests run against a REAL `dendrite`
//! Matrix homeserver subprocess — there is intentionally NO
//! `MockMatrixApiClient`.  The `DendriteFixture` test helper lives in
//! `crates/ah-rest-server/tests/matrix_fixtures/`.
//!
//! ## E2EE deferred
//!
//! Matrix's olm/megolm end-to-end encryption is a significant addition
//! (per-device keys, key backup, verification flows).  Initial v1
//! requires unencrypted rooms.  A future
//! `Matrix-Channel-E2EE.milestones.org` will land it.

pub mod client;
pub mod events;
pub mod mentions;

#[cfg(test)]
mod tests;

pub use client::{
    MATRIX_CHANNEL_TYPE, MatrixApiClient, MatrixError, MatrixLoginResponse, MatrixMember,
    MatrixSyncResponse, MatrixUserProfile, RealMatrixApiClient,
};
pub use events::{ParsedMatrixEvent, ParsedMatrixInvite, parse_sync_response};
pub use mentions::{detect_mention, MentionScan};
