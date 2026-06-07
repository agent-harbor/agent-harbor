// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Per-network adapter implementations of the [`crate::ConversationalChannel`]
//! trait.
//!
//! # Layout
//!
//! Each network gets its own submodule with the same internal shape:
//!
//! - `client.rs` — `<Network>ApiClient` trait + `Real…` + `Mock…`
//!   implementations.  The trait lists every API surface the dispatcher
//!   and onboarding flow need.
//! - `events.rs` — webhook / gateway envelope parsing into the
//!   network-agnostic `ChatInboundMessage` shape.
//! - `signature.rs` — webhook signature verification (HMAC-SHA256 for
//!   Slack/GitHub/GitLab, RS256 JWT for Teams, etc.).
//! - `block_kit.rs` / `markdown.rs` / `adf.rs` — Markdown → wire format
//!   transformers for outbound rendering.
//! - `tests.rs` — adapter-level unit tests.
//!
//! Telegram pre-dates this layout and still lives at
//! `crate::telegram_api` for compatibility; future adapters (GitHub,
//! GitLab, Linear, ...) land under this `adapters/` tree alongside
//! `slack/`.
//!
//! The top-level `crate::ConversationalChannel` trait is the
//! network-agnostic contract every adapter implements.

pub mod email;
pub mod github;
pub mod gitlab;
pub mod irc;
pub mod linear;
pub mod matrix;
pub mod slack;
pub mod whatsapp;
pub mod zulip;
