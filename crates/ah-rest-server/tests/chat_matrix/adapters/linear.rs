// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Linear adapter for the cross-network chat matrix harness.
//!
//! Copied helpers from `linear_m1.rs` (and trimmed) — the matrix
//! harness deliberately keeps its own copy so per-network tests can
//! evolve without rippling here.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use ah_bot_manager::adapters::linear::signature::{LINEAR_SIGNATURE_HEADER, compute_signature};
use ah_bot_manager::{
    BoundedThread, ChannelStore, ChatInboundMessage, ChatOrgInstallStore, CreateChannelParams,
    CreateOrgInstallParams, LinearApiClient, MockLinearApiClient,
};
use ah_local_db::{DEFAULT_TENANT_ID, TenantContext};
use ah_rest_server::linear_inbound::{
    LinearDispatcherTiming, ScriptedLinearDispatcher, SingleLinearClientResolver, install_to_org,
};

use crate::chat_matrix::{ChatMatrixAdapter, ChatMatrixContext};

const SIGNING_SECRET: &str = "test-linear-matrix-signing-secret";

pub struct LinearMatrixAdapter {
    delivery_seed: AtomicU64,
    /// Stash for the last scripted dispatcher we installed onto the
    /// AppState — the EventDriven matrix scenario reads its
    /// `seen()` count.  We can't downcast through
    /// `dyn LinearInboundDispatcher`, so we hold a concrete handle
    /// here instead.
    last_dispatcher: std::sync::Mutex<Option<Arc<ScriptedLinearDispatcher>>>,
}

impl LinearMatrixAdapter {
    pub fn new() -> Self {
        Self {
            delivery_seed: AtomicU64::new(1),
            last_dispatcher: std::sync::Mutex::new(None),
        }
    }

    fn next_webhook_id(&self) -> String {
        let n = self.delivery_seed.fetch_add(1, Ordering::SeqCst);
        format!("wh-matrix-linear-event-{n}")
    }

    /// Hand back the scripted dispatcher installed by the last
    /// [`Self::setup_install_with_binding`] call.  Used by the
    /// EventDriven scenario.
    pub fn last_scripted_dispatcher(&self) -> Option<Arc<ScriptedLinearDispatcher>> {
        self.last_dispatcher.lock().expect("lock").clone()
    }
}

/// Copied from linear_m1.rs — kept distinct to avoid blast-radius on
/// existing tests.
async fn seed_linear_install(
    channel_store: &dyn ChannelStore,
    install_store: &ChatOrgInstallStore,
    webhook_secret: &str,
    workspace_id: &str,
) {
    let tenant = TenantContext::default();
    let channel = channel_store
        .create(
            &tenant,
            &CreateChannelParams {
                channel_type: "linear".to_string(),
                chat_id: None,
                token: Some("placeholder".to_string()),
                agent: None,
                workspace_path: None,
                model: None,
                config: HashMap::new(),
                purpose: None,
                transport: None,
                production: false,
                id: None,
            },
        )
        .await
        .expect("create channels row");

    install_store
        .create(CreateOrgInstallParams {
            channel_id: channel.record.id.clone(),
            channel_type: "linear".to_string(),
            platform_org_id: workspace_id.to_string(),
            platform_base_url: None,
            access_token_enc: b"placeholder".to_vec(),
            tenant_id: DEFAULT_TENANT_ID.to_string(),
            installed_by_ah_user_id: "installer".to_string(),
            install_metadata: Some(serde_json::json!({
                "webhook_secret": webhook_secret,
                "signing_secret": SIGNING_SECRET,
                "access_token": "lin-oauth-fixture-token",
                "bot_handle": "ah-bot",
            })),
            enterprise_id: None,
        })
        .await
        .expect("create chat_org_installs row");
}

fn sign_for_test(body: &[u8]) -> String {
    compute_signature(SIGNING_SECRET.as_bytes(), body)
}

/// Build an `AppUserNotification` envelope.  The `body` is the
/// triggering comment's body — note the EventDriven contract: the
/// presence of `@bot` in the body is irrelevant; what matters is that
/// Linear delivered the webhook in the first place.
fn app_user_notification_envelope(
    workspace_id: &str,
    issue_id: &str,
    comment_id: &str,
    actor_id: &str,
    body: &str,
    webhook_id: &str,
) -> serde_json::Value {
    serde_json::json!({
        "type": "AppUserNotification",
        "action": "issueMention",
        "createdAt": "2026-06-06T12:00:00Z",
        "organizationId": workspace_id,
        "webhookId": webhook_id,
        "webhookTimestamp": chrono::Utc::now().timestamp_millis(),
        "notification": {
            "id": format!("notif-{webhook_id}"),
            "issueId": issue_id,
            "issue": {
                "id": issue_id,
                "identifier": "MAT-7",
                "title": "matrix issue",
            },
            "commentId": comment_id,
            "comment": {
                "id": comment_id,
                "body": body,
                "user": { "id": actor_id, "name": "Alice Author" },
            },
            "actor": { "id": actor_id, "name": "Alice Author" },
            "mentionedUsers": [{ "id": "bot-uuid" }],
        }
    })
}

#[async_trait::async_trait]
impl ChatMatrixAdapter for LinearMatrixAdapter {
    fn channel_type(&self) -> &'static str {
        "linear"
    }

    fn supports_fetch_thread(&self) -> bool {
        true
    }

    fn supports_event_driven_mentions(&self) -> bool {
        true
    }

    async fn setup_install_with_binding(
        &self,
        state: &mut ah_rest_server::state::AppState,
        workspace_id: &str,
    ) -> ChatMatrixContext {
        let suffix = self.delivery_seed.load(Ordering::SeqCst);
        let webhook_secret = format!("wh-matrix-linear-{suffix}");
        // Linear doesn't have a separate "binding" step — the install
        // owns the workspace.  The `workspace_id` becomes the
        // `platform_org_id`, which is also the bound workspace surface.
        seed_linear_install(
            state.channel_store.as_ref(),
            state.chat_org_installs.as_ref(),
            &webhook_secret,
            workspace_id,
        )
        .await;

        let mock = Arc::new(MockLinearApiClient::new());
        mock.set_agent_session_id(format!("matrix-session-{suffix}"));
        // Use a heartbeat interval that won't fire during the test
        // window; the M1 test does the same.
        let dispatcher = ScriptedLinearDispatcher::with_timing(
            "matrix scripted reply",
            LinearDispatcherTiming {
                heartbeat_interval: Duration::from_secs(60),
            },
        );
        // Stash the scripted dispatcher so the EventDriven scenario can
        // read its `seen()` count later (we can't downcast through
        // dyn LinearInboundDispatcher).
        *self.last_dispatcher.lock().expect("lock") = Some(dispatcher.clone());
        state.linear_dispatcher = Some(dispatcher);
        state.linear_api_per_row = Some(Arc::new(SingleLinearClientResolver {
            client: mock.clone(),
        }));

        let issue_id = format!("matrix-issue-{suffix}");
        let comment_id = format!("matrix-comment-{suffix}");
        let actor_id = format!("matrix-actor-{suffix}");

        let mut extras = HashMap::new();
        extras.insert("issue_id".to_string(), issue_id.clone());
        extras.insert("comment_id".to_string(), comment_id.clone());
        extras.insert("actor_id".to_string(), actor_id);

        ChatMatrixContext {
            channel_type: "linear".to_string(),
            install_id: format!("linear-matrix-{suffix}"),
            // Linear's "addressable id" for the matrix is the issue —
            // its EventDriven dispatch keys on issueId in the
            // notification envelope.
            platform_chat_or_project_id: issue_id,
            platform_user_id: format!("matrix-user-{suffix}"),
            mock_client: mock as Arc<dyn std::any::Any + Send + Sync>,
            mock_client_secondary: None,
            signing_secret: SIGNING_SECRET.to_string(),
            webhook_secret,
            workspace_id: workspace_id.to_string(),
            extras,
        }
    }

    async fn push_invocation_event(
        &self,
        addr: SocketAddr,
        ctx: &ChatMatrixContext,
        body: &str,
    ) -> anyhow::Result<()> {
        let comment_id = ctx
            .extras
            .get("comment_id")
            .cloned()
            .unwrap_or_else(|| "matrix-comment-default".to_string());
        let actor_id = ctx
            .extras
            .get("actor_id")
            .cloned()
            .unwrap_or_else(|| "matrix-actor-default".to_string());
        let env = app_user_notification_envelope(
            &ctx.workspace_id,
            &ctx.platform_chat_or_project_id,
            &comment_id,
            &actor_id,
            body,
            &self.next_webhook_id(),
        );
        post_webhook(addr, &ctx.webhook_secret, &env).await
    }

    fn seed_thread_with_comments(&self, ctx: &ChatMatrixContext, count: usize) {
        let mock = ctx
            .mock_client
            .clone()
            .downcast::<MockLinearApiClient>()
            .expect("linear mock downcast");
        let issue_id = ctx.platform_chat_or_project_id.clone();
        let comments: Vec<ChatInboundMessage> = (0..count)
            .map(|i| ChatInboundMessage {
                channel_type: "linear".to_string(),
                platform_message_id: format!("c-{i}"),
                platform_chat_id: issue_id.clone(),
                platform_user_id: "matrix-actor".to_string(),
                author_display: Some("matrix-actor".to_string()),
                body: format!("matrix comment #{i}"),
                timestamp: 1_700_000_000 + i as i64,
                thread_ref: Some(issue_id.clone()),
            })
            .collect();
        let thread = BoundedThread {
            title: "matrix issue".to_string(),
            body: "the body".to_string(),
            comments,
            metadata: std::collections::HashMap::new(),
            latest_message: Some(format!("c-{}", count.saturating_sub(1))),
        };
        mock.set_thread(&issue_id, thread);
    }

    async fn fetch_thread_comment_count(
        &self,
        ctx: &ChatMatrixContext,
    ) -> anyhow::Result<usize> {
        let mock = ctx
            .mock_client
            .clone()
            .downcast::<MockLinearApiClient>()
            .map_err(|_| anyhow::anyhow!("linear mock downcast failed"))?;
        let install = synthetic_install(&ctx.workspace_id);
        let org = install_to_org(&install);
        let thread = mock
            .fetch_issue(&org, &ctx.platform_chat_or_project_id)
            .await
            .map_err(|e| anyhow::anyhow!("linear fetch_issue failed: {e}"))?;
        Ok(thread.comments.len())
    }

    async fn outbound_count(&self, ctx: &ChatMatrixContext) -> usize {
        if let Ok(mock) = ctx.mock_client.clone().downcast::<MockLinearApiClient>() {
            mock.outbox().len()
        } else {
            0
        }
    }

    async fn lookup_bound_workspace(
        &self,
        _state: &ah_rest_server::state::AppState,
        ctx: &ChatMatrixContext,
    ) -> Option<String> {
        // Linear has no per-room binding — the install IS the binding.
        // Return the workspace_id stored on the context unconditionally.
        Some(ctx.workspace_id.clone())
    }
}

fn synthetic_install(platform_org_id: &str) -> ah_bot_manager::ChatOrgInstall {
    ah_bot_manager::ChatOrgInstall {
        id: 1,
        channel_id: "channel-matrix".to_string(),
        channel_type: "linear".to_string(),
        platform_org_id: platform_org_id.to_string(),
        platform_base_url: None,
        access_token_enc: b"placeholder".to_vec(),
        tenant_id: DEFAULT_TENANT_ID.to_string(),
        installed_by_ah_user_id: "installer".to_string(),
        installed_at: chrono::Utc::now().to_rfc3339(),
        revoked_at: None,
        install_metadata: Some(
            serde_json::json!({
                "access_token": "lin-oauth-fixture-token",
                "bot_handle": "ah-bot",
            })
            .to_string(),
        ),
        enterprise_id: None,
    }
}

async fn post_webhook(
    addr: SocketAddr,
    webhook_secret: &str,
    body: &serde_json::Value,
) -> anyhow::Result<()> {
    let body_bytes = serde_json::to_vec(body)?;
    let sig = sign_for_test(&body_bytes);
    let url = format!("http://{addr}/api/v1/chat/linear/webhook/{webhook_secret}");
    let resp = reqwest::Client::new()
        .post(&url)
        .header(LINEAR_SIGNATURE_HEADER, &sig)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body_bytes)
        .send()
        .await?;
    let status = resp.status();
    anyhow::ensure!(status.is_success(), "linear webhook returned {}", status);
    Ok(())
}
