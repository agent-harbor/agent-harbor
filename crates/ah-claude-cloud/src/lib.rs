// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Client for the Claude Code for web cloud-session API and the cloud-session
//! state mapping.
//!
//! Governing spec: `specs/3rd-Party-Agents/Claude-Code-Web.md`, section
//! "Design: API client, states, registry, `list` / `status` / `log` / `send`
//! (CLD-M2)"; milestone CLD-M2 of
//! `milestones/2026-11-19-Cloud-Sessions.milestones.org`.
//!
//! * [`api`]: the wire types, lenient so an unseen field or value survives;
//! * [`token`]: where the access token comes from ([`token::TokenSource`]),
//!   the redacted [`token::AccessToken`], and the account label;
//! * [`client`]: the async [`client::CloudClient`] for list, get, events and
//!   send, with the typed [`error::CloudError`];
//! * [`state`]: [`state::derive_state`], the one function that maps a session
//!   to a CLD-AREQ2 state, and the event helpers `status` needs.
//!
//! The client never refreshes a login: refreshing rotates the refresh token,
//! which belongs to its holder (CLD-AREQ6, CLD-AREQ13).

pub mod api;
pub mod client;
pub mod error;
pub mod state;
pub mod token;

pub use client::CloudClient;
pub use error::CloudError;
pub use state::{CloudState, DerivedState, derive_state};
pub use token::{AccessToken, CloudEnv, TokenSource};
