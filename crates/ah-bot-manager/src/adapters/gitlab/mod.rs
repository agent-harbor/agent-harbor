// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! GitLab adapter for the AH `ConversationalChannel` abstraction.
//!
//! M1 of the GitLab-Channel initiative: ship the [`GitLabApiClient`]
//! trait, the real (`reqwest`-based) and mock implementations, the
//! OAuth + Group Access Token hybrid auth machinery, the modern
//! `webhook-signature` HMAC-SHA256 verifier (+ legacy
//! `X-Gitlab-Token` shared-secret fallback), the GraphQL-based
//! `fetch_thread` round-trip + discussion-preservation policy, and
//! the [`crate::ConversationalChannel`] impl declaring GitLab's
//! per-axis values:
//!
//! - `channel_type = "gitlab"`
//! - `conversation_unit = BoundedThread`
//! - `body_format = Markdown` (GitLab Flavored Markdown)
//! - `mention_resolution = StringMatch { bot_handle }`
//! - `auth_model = OAuthWithRefresh { authorize_url, token_url, scopes }`
//!   for the user-bind flow; service calls use a Group Access Token
//! - `webhook_signature_scheme = HmacSha256 { header: "webhook-signature", … }`
//!   (modern); legacy `X-Gitlab-Token` shared-secret fallback also covered
//! - `recommended_inbound_transport = Webhook`
//! - `attention_capability = FullReadActOnMention`
//! - `extract_delivery_id = headers["webhook-id"]`
//!
//! # OAuth + Group Access Token hybrid
//!
//! GitLab has no GitHub-Apps equivalent.  The two closest primitives
//! are:
//!
//! 1. **OAuth applications** (~2 h access tokens + refresh).  Used by
//!    AH for *user-identity linking* (Sign in with GitLab; the user-
//!    bind flow in M2).  Refreshed automatically ~5 min before
//!    expiry; refresh tokens are rotated on every refresh.
//! 2. **Group Access Tokens** (GAT; long-lived bearer tokens, group-
//!    scoped).  Used by AH for the bot's **service** read/write
//!    calls (issue / MR / discussion fetches, note posts).  GATs are
//!    minted by the tenant admin via the GitLab UI / API after
//!    install and pasted into AH; AH stores them envelope-encrypted
//!    in the `chat_org_installs` row.
//!
//! Operationally, **most** [`GitLabApiClient`] calls in M1 use the
//! GAT.  Only the [`GitLabApiClient::refresh_oauth_token`] call uses
//! the OAuth refresh token (and obtains a new access + refresh
//! token).  Each method's doc-comment documents which token it
//! reaches for.
//!
//! # Self-hosted dominance + per-tenant base URL
//!
//! The majority of GitLab installations are self-hosted (`gitlab.com`
//! vs. `gitlab.<company>.com` vs. on-prem).  Per-tenant
//! `platform_base_url` in `chat_org_installs` is **mandatory** — the
//! adapter's `reqwest` base URL parameter switches per install.
//! [`client::RealGitLabApiClient::endpoint_for`] honours an
//! `install.extra["platform_base_url"]` override when present.
//!
//! # Hand-rolled (not the `gitlab` crate)
//!
//! No mature GitLab Rust client crate exists; the `gitlab` crate on
//! crates.io is sparsely maintained, lacks the GraphQL surface we
//! need for [`GitLabApiClient::fetch_issue`], and doesn't expose a
//! per-install base URL knob suitable for wiremock.  A hand-rolled
//! `reqwest` client is straightforward, mirrors the GitHub adapter's
//! shape, and lets the tests drive a per-test wiremock without
//! macro-layer surgery.

pub mod auth;
pub mod client;
pub mod events;
pub mod graphql;
pub mod signature;

#[cfg(test)]
mod tests;

pub use auth::{GitLabRefreshedToken, refresh_oauth_token_against};
pub use client::{
    DEFAULT_GITLAB_BASE_URL, DEFAULT_THREAD_BUDGET, GITLAB_CHANNEL_TYPE, GitLabApiClient,
    GitLabDiscussion, GitLabError, GitLabGroup, GitLabIssuableKind, GitLabIssue,
    GitLabMergeRequest, GitLabNote, GitLabProject, GitLabProjectMember, GitLabUser,
    MockGitLabApiClient, PostNoteCall, RealGitLabApiClient,
};
pub use events::{GitLabThreadKind, ParsedGitLabEvent, parse_inbound};
pub use graphql::{build_issue_query, parse_thread_response};
pub use signature::{
    GITLAB_DELIVERY_HEADER, GITLAB_LEGACY_TOKEN_HEADER, GITLAB_SIGNATURE_HEADER, SignatureError,
    compute_signature, verify_signature,
};
