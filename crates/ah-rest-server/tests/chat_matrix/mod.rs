// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cross-network chat matrix test harness (the conversational-channel
//! initiative's deferred wrap-up).
//!
//! This module defines the [`ChatMatrixAdapter`] trait + a per-network
//! impl for each of the five chat-network adapters that shipped in the
//! per-network milestones (Telegram, Slack, GitHub, GitLab, Linear),
//! plus a couple of helper scenarios used by the matrix test files at
//! `crates/ah-rest-server/tests/chat_matrix_*.rs`.
//!
//! The trait is deliberately small — it is the union of the surfaces
//! the matrix tests need (Flow B picker, attention classifier
//! invocation, BoundedThread fetch, self-hosted base URL routing,
//! EventDriven dispatch).  Per-adapter helpers are intentionally
//! copy-pasted from the per-network test files so the matrix tests
//! cannot regress those files (and vice versa).  See the
//! `// Copied from <test_file>` comments at the head of each per-
//! adapter impl.
//!
//! The 7 deferred verification entries this module covers:
//!
//!   1. `chat_matrix_flow_b_includes_slack` — Slack-Chat.milestones.org
//!   2. `chat_matrix_attention_model_includes_slack` — Slack-Chat
//!   3. `chat_matrix_thread_fetch_github` — GitHub-Channel
//!   4. `chat_matrix_thread_fetch_gitlab` — GitLab-Channel
//!   5. `chat_matrix_thread_fetch_linear` — Linear-Channel
//!   6. `chat_matrix_self_hosted_base_url` — GitLab-Channel
//!   7. `chat_matrix_event_driven_mentions` — Linear-Channel

// reason: this matrix test harness exports a shared surface used by
// multiple `chat_matrix_*` test binaries; each binary uses only a
// subset of the items, which would otherwise drown clippy in
// `dead_code` warnings.
#![allow(dead_code)]

pub mod adapters;
pub mod scenarios;

use std::any::Any;
use std::net::SocketAddr;
use std::sync::Arc;

/// Per-adapter context returned by [`ChatMatrixAdapter::setup_install_with_binding`].
/// Threaded through subsequent helper calls.  The trait keeps this
/// shape network-agnostic; per-adapter impls downcast `mock_client`
/// to their concrete `Mock*ApiClient` type inside their own methods.
pub struct ChatMatrixContext {
    /// `"telegram"` / `"slack"` / `"github"` / `"gitlab"` / `"linear"`.
    pub channel_type: String,
    /// Seeded install row id (string form; some adapters use i64 here).
    pub install_id: String,
    /// Platform-side id used to address the bound room/project
    /// (telegram chat_id, slack channel_id, github repo_id, gitlab
    /// project_id, linear issue_id).
    pub platform_chat_or_project_id: String,
    /// Platform-side user id used as the inbound commenter.
    pub platform_user_id: String,
    /// Type-erased per-adapter mock handle.  Each impl downcasts to
    /// its concrete `Mock*ApiClient` type.
    pub mock_client: Arc<dyn Any + Send + Sync>,
    /// Optional second mock client (used by the self-hosted base URL
    /// scenario, which seeds two installs in one fixture).
    pub mock_client_secondary: Option<Arc<dyn Any + Send + Sync>>,
    /// Per-install signing secret (for adapters that sign webhook bodies).
    pub signing_secret: String,
    /// Per-install webhook secret (URL path segment).
    pub webhook_secret: String,
    /// Bound workspace id.
    pub workspace_id: String,
    /// Adapter-specific extras (per-network metadata, IDs, etc.).
    /// Used to thread additional state between setup and helper calls
    /// without bloating the trait surface.
    pub extras: std::collections::HashMap<String, String>,
}

/// Cross-network parity trait — the matrix tests iterate over adapters
/// implementing this trait and assert that each one satisfies the same
/// behavioural contract.
///
/// Per-adapter `bail!` defaults are deliberately documented per method
/// so a matrix test can opt-in / opt-out per adapter without a separate
/// trait split.  Use [`Self::supports_flow_b`] and
/// [`Self::supports_fetch_thread`] to gate.
#[async_trait::async_trait]
pub trait ChatMatrixAdapter: Send + Sync {
    /// `"telegram"` / `"slack"` / ...
    fn channel_type(&self) -> &'static str;

    /// True if this adapter participates in the Flow B (workspace
    /// picker) matrix scenario.  Linear's user-bind is OAuth (no Flow
    /// B); GitHub/GitLab Flow B is implemented but not used by the
    /// matrix file (those run their own per-adapter Flow B in
    /// {github,gitlab}_m2.rs).
    fn supports_flow_b(&self) -> bool {
        false
    }

    /// True if this adapter participates in the BoundedThread fetch
    /// matrix scenario.
    fn supports_fetch_thread(&self) -> bool {
        false
    }

    /// True if this adapter participates in the EventDriven mention
    /// matrix scenario.
    fn supports_event_driven_mentions(&self) -> bool {
        false
    }

    /// True if this adapter participates in the self-hosted base URL
    /// matrix scenario.
    fn supports_self_hosted_base_url(&self) -> bool {
        false
    }

    /// Set up an install + room/project binding in the DB.  Returns a
    /// [`ChatMatrixContext`] the test threads through subsequent
    /// calls.  The setup includes whatever per-network seed rows the
    /// dispatcher needs to route an inbound event (chat_org_installs,
    /// chat_room_bindings or chat_project_bindings, mock client wiring,
    /// etc.).
    async fn setup_install_with_binding(
        &self,
        state: &mut ah_rest_server::state::AppState,
        workspace_id: &str,
    ) -> ChatMatrixContext;

    /// Set up an install but leave the room/project UNBOUND, and inject
    /// the given workspace list so the Flow B picker has something to
    /// show.  Only adapters with `supports_flow_b()` need to implement
    /// this.
    async fn setup_install_for_flow_b(
        &self,
        state: &mut ah_rest_server::state::AppState,
        workspaces: Vec<(String, String)>,
    ) -> ChatMatrixContext {
        let _ = (state, workspaces);
        unimplemented!("setup_install_for_flow_b not implemented for this adapter")
    }

    /// Push a synthetic "bot is invoked" event through the network's
    /// webhook handler.  `body` is the user-message text (or thread
    /// body for thread-fetch tests).
    async fn push_invocation_event(
        &self,
        _addr: SocketAddr,
        _ctx: &ChatMatrixContext,
        _body: &str,
    ) -> anyhow::Result<()> {
        anyhow::bail!("push_invocation_event not implemented for this adapter")
    }

    /// Push an "ambient" (unaddressed) message — used by the attention
    /// scenario to verify that the classifier buffers it.
    async fn push_ambient_event(
        &self,
        addr: SocketAddr,
        ctx: &ChatMatrixContext,
        body: &str,
    ) -> anyhow::Result<()> {
        // Default: same as invocation event but with a "plain text"
        // body; adapters override when they need a distinct envelope.
        self.push_invocation_event(addr, ctx, body).await
    }

    /// Push a "user runs /connect (bare)" event for Flow B picker tests.
    async fn push_bare_connect(
        &self,
        _addr: SocketAddr,
        _ctx: &ChatMatrixContext,
    ) -> anyhow::Result<()> {
        anyhow::bail!("Flow B not supported by this adapter")
    }

    /// Push the picker selection (`/connect 1` or equivalent) — used by
    /// the Flow B scenario right after the picker appears.
    async fn push_picker_selection(
        &self,
        _addr: SocketAddr,
        _ctx: &ChatMatrixContext,
        _index: usize,
    ) -> anyhow::Result<()> {
        anyhow::bail!("Flow B not supported by this adapter")
    }

    /// Read the count of outbound (agent-reply or picker) messages.
    async fn outbound_count(&self, _ctx: &ChatMatrixContext) -> usize {
        0
    }

    /// Return concatenated outbound bodies (across all messages /
    /// ephemerals / comments).  Used by the Flow B scenario to assert
    /// the picker text contains both workspace names.
    async fn read_outbound_bodies(&self, _ctx: &ChatMatrixContext) -> Vec<String> {
        Vec::new()
    }

    /// Fetch a thread via the adapter's `fetch_thread`.  Only meaningful
    /// for BoundedThread adapters.  Returns the comment count.
    async fn fetch_thread_comment_count(&self, _ctx: &ChatMatrixContext) -> anyhow::Result<usize> {
        anyhow::bail!("fetch_thread not supported by this adapter")
    }

    /// Seed a thread with `count` comments — used by the thread-fetch
    /// scenario before [`Self::fetch_thread_comment_count`] is called.
    fn seed_thread_with_comments(&self, _ctx: &ChatMatrixContext, _count: usize) {}

    /// Look up the active room/project binding for the adapter's
    /// `(channel_type, platform_chat_or_project_id)` pair.  Returns
    /// the bound workspace_id (or `None` if no binding is active).
    /// Default impl reads from `state.chat_room_bindings` which is the
    /// store used by Telegram + Slack; GitHub/GitLab override to read
    /// from `chat_project_bindings`.  Linear has no Flow B binding so
    /// it falls back to a `None` return.
    async fn lookup_bound_workspace(
        &self,
        state: &ah_rest_server::state::AppState,
        ctx: &ChatMatrixContext,
    ) -> Option<String> {
        let store = state.chat_room_bindings.clone();
        store
            .get_active(self.channel_type(), &ctx.platform_chat_or_project_id)
            .await
            .ok()
            .flatten()
            .filter(|b| b.is_active())
            .map(|b| b.workspace_id)
    }
}
