// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! GitHub adapter for the AH `ConversationalChannel` abstraction.
//!
//! M1 of the GitHub-Channel initiative: ship the [`GitHubApiClient`]
//! trait, the real (`reqwest`-based) and mock implementations,
//! GitHub App JWT minting + installation token caching, the
//! `X-Hub-Signature-256` HMAC verifier, the GraphQL-based
//! `fetch_thread` round-trip + truncation policy, and the
//! [`crate::ConversationalChannel`] impl declaring GitHub's per-axis
//! values:
//!
//! - `channel_type = "github"`
//! - `conversation_unit = BoundedThread`
//! - `body_format = GfmMarkdown` (GitHub-Flavored Markdown)
//! - `mention_resolution = StringMatch { bot_handle }`
//! - `auth_model = GitHubAppLike { app_pem_path, installation_id_field }`
//! - `webhook_signature_scheme = HmacSha256 { header: "X-Hub-Signature-256", … }`
//! - `recommended_inbound_transport = Webhook`
//! - `attention_capability = FullReadActOnMention` (BoundedThread
//!   variant: every webhook is a candidate; @-mention is the
//!   classifier signal)
//! - `extract_delivery_id = headers["X-GitHub-Delivery"]`
//!
//! # Hand-rolled (not `octocrab`)
//!
//! `octocrab`'s configurable-base-URL path is awkward to wire to a
//! per-test wiremock at the type level, and pulling it in for an 11-
//! endpoint surface that's mostly single JSON POSTs is overkill.  A
//! hand-rolled `reqwest` client is ~600 LOC, easier to test, and
//! avoids the macro layer.  M3 may revisit when the GitHub Enterprise
//! Server per-tenant base URL knob lands and we need richer pagination
//! across organisations.
//!
//! # OAuth onboarding is M2
//!
//! `user_onboarding()` returns an `OnboardingStrategy::OAuthRedirect`
//! with a stub URL.  The actual OAuth handler (and `Sign in with
//! GitHub` flow) ships in M2.
//!
//! # M3: per-install concurrency + secondary rate-limit + GHES + pagination
//!
//! The [`concurrency`] module adds the per-installation concurrency
//! limiter ([`GitHubInstallationLimiter`] / [`GitHubLimiterRegistry`])
//! and the shared pause-state ([`GitHubPauseState`]) used by the
//! secondary rate-limit handling path.  [`client::RealGitHubApiClient`]
//! carries both via `Arc`-cloned fields; each adapter call acquires
//! one permit + lets [`client::RealGitHubApiClient::handle_response_for`]
//! inspect rate-limit headers on the response.  GHES support lives in
//! [`client::RealGitHubApiClient::endpoint_for`], which prefers the
//! install's `extra["platform_base_url"]` over the client's default
//! when present.  Long-thread pagination lives in
//! [`client::RealGitHubApiClient::fetch_thread_paginated_with_budget`],
//! which walks the GraphQL `endCursor` until either `hasNextPage` is
//! `false` or a safety cap of `5 * budget` is reached.
//!
//! # Forge writes
//!
//! [`forge_write::GitHubForgeWriteClient`] implements the forge-neutral
//! [`crate::forge_write::ForgeWriteClient`] (branch, pull-request and merge
//! writes for server-initiated workflows) over the same token cache, limiter
//! and pause state.

pub mod auth;
pub mod client;
pub mod concurrency;
pub mod events;
pub mod forge_write;
pub mod graphql;
pub mod signature;

#[cfg(test)]
mod tests;

pub use auth::{
    APP_JWT_TTL, INSTALLATION_TOKEN_TTL, InstallationToken, InstallationTokenCache,
    global_installation_token_cache, mint_app_jwt, mint_app_jwt_at,
};
pub use client::{
    DEFAULT_GITHUB_BASE_URL, DEFAULT_THREAD_BUDGET, GITHUB_CHANNEL_TYPE, GitHubApiClient,
    GitHubComment, GitHubError, GitHubInstallationMetadata, GitHubInstallationRepo, GitHubIssue,
    GitHubUser, MockGitHubApiClient, PostDiscussionCommentCall, PostIssueCommentCall,
    PostPrReviewCommentCall, RealGitHubApiClient,
};
pub use concurrency::{
    DEFAULT_PER_INSTALL_CONCURRENCY, GitHubInstallationLimiter, GitHubLimiterRegistry,
    GitHubPauseState, LONG_QUEUE_WARN_THRESHOLD, QueuedDelivery, parse_pause_from_headers,
};
pub use events::{
    GitHubInstallRepoRef, GitHubThreadKind, ParsedGitHubEvent, ParsedGitHubManagementEvent,
    parse_inbound, parse_management_event,
};
pub use forge_write::{DEFAULT_FORGE_REQUEST_TIMEOUT, GitHubForgeWriteClient};
pub use graphql::{
    DISCUSSION_QUERY, ISSUE_OR_PULL_REQUEST_QUERY, apply_truncation, build_discussion_query,
    build_issue_or_pull_request_query, parse_thread_response,
};
pub use signature::{
    GITHUB_DELIVERY_HEADER, GITHUB_EVENT_HEADER, GITHUB_SIGNATURE_HEADER, SignatureError,
    compute_signature, verify_signature,
};
