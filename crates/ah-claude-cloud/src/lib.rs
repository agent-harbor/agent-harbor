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
//!   to a CLD-AREQ2 state, and the event helpers `status` needs;
//! * [`watch`] (re-exported from `ah-cloud-sessions`): the pure half of the CLD-M4 watcher (state-change, silent and
//!   batch events, the limit follow-up's reset time);
//! * [`archive`]: archiving after landing, behind a trait and a gate while
//!   the endpoint is not verified live;
//! * [`bundle`], [`repo_url`] and [`multi_repo`]: patch bundles, repository
//!   URL identity and the several-repositories launch plan of CLD-AREQ8,
//!   which `ah cloud land` (CLD-AREQ9) and the launcher use (section
//!   "Design: `land`, patch bundles and several repositories (CLD-M5)").
//!
//! * [`login`], [`usage`], [`depletion`], [`preflight`] and [`launcher`]:
//!   the CLD-M3 launcher (section "Design: preflight, launcher and
//!   depletion policy (CLD-M3)"): the per-account login trait, usage
//!   readings and the session-share calibration, the depletion policy, the
//!   preflight's checks, and the pty launcher with its host gate.
//!
//! * [`service`]: [`ClaudeService`], Claude Code as the first
//!   `ah_cloud_sessions::CloudService` (CENV-M4).
//!
//! The client never refreshes a login: refreshing rotates the refresh token,
//! which belongs to its holder (CLD-AREQ6, CLD-AREQ13).

pub mod api;
pub mod archive;
pub mod bundle;
pub mod client;
pub mod depletion;
pub mod error;
pub mod launcher;
pub mod login;
pub mod multi_repo;
pub mod preflight;
pub mod provision;
pub mod repo_url;
pub mod resets;
pub mod service;
pub mod state;
pub mod token;
pub mod usage;
/// The watcher's pure half, service-neutral since CENV-M4.
pub use ah_cloud_sessions::watch;

pub use client::CloudClient;
pub use error::CloudError;
pub use service::ClaudeService;
pub use state::{CloudState, DerivedState, derive_state};
pub use token::{AccessToken, CloudEnv, TokenSource};
