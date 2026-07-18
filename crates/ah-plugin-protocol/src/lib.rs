// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared, versioned Plugin Protocol contract for the experimental Agent Harbor
//! Plugin Framework, plus the core-side helpers that consume it.
//!
//! See `specs/Public/Plugin-Framework.md`. This crate holds:
//!
//! - [`messages`] — the typed JSON-RPC-style protocol messages, with
//!   unknown-field preservation and version negotiation (AMPA discipline).
//! - [`schema`] — the shared JSON Schema and a validator, used identically by the
//!   JavaScript Plugin Host (producer) and the Rust core (consumer).
//! - [`compositor`] — VT-parsing a plugin's ANSI terminal frame and compositing
//!   it into a host-allocated ratatui `Rect` (the `ah-tui` path).
//! - [`relay`] — turning a WebUI HTML frame into an SSE event on the existing
//!   `ah-rest-server` fan-out, demuxed by contribution id.
//! - [`gate`] — the `experimental.plugins` gate that keeps everything inert
//!   unless explicitly opted in.
//!
//! The whole framework is EXPERIMENTAL and off by default.

pub mod compositor;
pub mod container;
pub mod gate;
pub mod messages;
pub mod relay;
pub mod schema;

pub use container::{PanelContainer, Scope};
pub use messages::{
    BoxSize, ContributionCloseParams, ContributionEventParams, ContributionOpenParams,
    ContributionResizeParams, EventPayload, HelloParams, Message, Negotiation, PROTOCOL_MAJOR,
    PROTOCOL_MINOR, PanelContribution, PanelTuiFrameParams, PanelWebFrameParams,
    PanelsRegisterParams, PluginManifest, negotiate,
};
