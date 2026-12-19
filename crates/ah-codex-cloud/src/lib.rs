// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Codex Cloud environment configurations over HTTPS
//! (`specs/Browser-Automation/Codex.md` § Environment operations).
//!
//! Codex Cloud keeps each reusable environment as a versioned configuration
//! on `https://codex-cloud-backend.chatgpt.com`: a create writes revision 1,
//! an edit writes a draft on top of the current version, and approving the
//! draft publishes the next revision. Codex offers a configuration for
//! selection (`codex exec --cloud --env <id>`) only from revision 2, so
//! [`EnvironmentClient::create_and_publish`] publishes once more right after
//! creating, as the `chatgpt.com/codex` web app does.
//!
//! The client authenticates with the Codex CLI's ChatGPT login
//! ([`login::CodexLogin`]) and never refreshes it: refreshing rotates the
//! refresh token, which the Codex CLI holds.
//!
//! What the client does not do (spec § Environment operations): it writes no
//! secrets or runtime requirements, and it does not drive the web app's
//! onboarding thread, which is the only place Codex runs an install script.
//!
//! Codex Cloud's tasks (milestone CENV-M7, `specs/Cloud-Environments.md`):
//!
//! * [`exec`]: launching and messaging threads through `codex exec --cloud`;
//! * [`threads`]: following them through the ThreadService (gRPC reads);
//! * [`patch`]: a thread's file changes as the patch bundle `ah cloud land`
//!   applies;
//! * [`repos`]: `owner/name` to the `github-<id>` a configuration takes;
//! * [`service`]: all of it as the [`ah_cloud_sessions::CloudService`]
//!   [`CodexService`].

pub mod client;
pub mod error;
pub mod exec;
pub mod login;
pub mod model;
pub mod patch;
pub mod repos;
pub mod service;
pub mod threads;

pub use client::{EnvironmentClient, PublishWait};
pub use error::CodexCloudError;
pub use login::{AccessToken, CodexEnv, CodexLogin};
pub use model::{
    EgressRule, EnvironmentConfig, EnvironmentDraft, EnvironmentSettings, EnvironmentSummary,
    EnvironmentUpdate, ListScope, MetadataChange, NetworkPolicy, Repository, SettingsChange,
    ShareSettings,
};
pub use service::{CodexService, LAUNCH_CAVEAT, apply_caveats};
