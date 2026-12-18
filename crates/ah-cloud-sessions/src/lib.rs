// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The service-neutral core of Agent Harbor's cloud environments and
//! sessions (`specs/Cloud-Environments.md`).
//!
//! * [`declaration`]: `.agents/cloud-environments.toml`, the workspace's one
//!   declaration of its environments and CPAF artifact families (CENV-D5);
//! * [`access`]: the CPAF access fragment, the credential and restore steps
//!   every service's setup runs;
//! * [`render`]: the pure function from a declared environment to one
//!   service's artifacts, and the rendered digest a binding records;
//! * [`service`]: the five services and their credential tiers;
//! * [`cloud_service`]: the [`CloudService`] trait every service implements
//!   (Claude Code's is `ah_claude_cloud::service::ClaudeService`), and
//!   [`cloud_service::PlannedService`] for a service whose implementation is
//!   a later milestone;
//! * [`copilot`]: GitHub Copilot cloud agent's [`CloudService`], over `gh`
//!   (CENV-M6);
//! * [`cursor_cloud`]: Cursor cloud agents and Grok Build as a
//!   [`CloudService`] over Cursor's Cloud Agents API, with `grok cloud send`
//!   as the launch route without an API key (CENV-M5);
//! * [`binding`]: which rendered digest each service environment carries,
//!   `apply` (written only when the digest changed) and drift;
//! * [`antigravity`]: Antigravity remote agents' [`CloudService`], over
//!   `agy --remote-agent` in a pty (CENV-M8);
//! * [`state`] and [`watch`]: the fixed task states and the watcher's pure
//!   half, moved here from `ah-claude-cloud` (CENV-M4), which re-exports
//!   them;
//! * [`capture`]: live event capture of remote sessions, launched or
//!   attached, normalized into the canonical `SessionEvent` stream
//!   (`specs/Cloud-Session-Event-Capture.md`).

pub mod access;
pub mod antigravity;
pub mod binding;
pub mod capture;
pub mod cloud_service;
pub mod copilot;
pub mod cursor_cloud;
pub mod declaration;
pub mod fit;
pub mod render;
pub mod service;
pub mod state;
pub mod watch;

pub use access::{AccessError, AccessFragment, resolve_access};
pub use binding::{ApplyError, ApplyOutcome, BindingStore, Drift};
pub use cloud_service::{CloudService, ServiceError};
pub use declaration::{DECLARATION_PATH, Declaration, DeclarationError, DeclaredEnvironment};
pub use fit::{Assessment, Baseline, BaselineError, Tier, Verdict};
pub use render::{Destination, RenderedArtifact, RenderedEnvironment, render};
pub use service::{CredentialTier, ServiceId, UnknownService};
