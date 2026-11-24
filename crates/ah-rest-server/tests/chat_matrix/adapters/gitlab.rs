// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! GitLab adapter for the cross-network chat matrix harness.
//!
//! Copied helpers from `gitlab_m1.rs` (and trimmed) — the matrix
//! harness deliberately keeps its own copy so per-network tests can
//! evolve without rippling here.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use ah_bot_manager::adapters::gitlab::signature::{
    GITLAB_DELIVERY_HEADER, GITLAB_SIGNATURE_HEADER, compute_signature,
};
use ah_bot_manager::{
    BoundedThread, ChannelStore, ChatInboundMessage, ChatOrgInstallStore, ChatProjectBindingStore,
    CreateChannelParams, CreateOrgInstallParams, CreateProjectBindingParams, GitLabApiClient,
    GitLabIssuableKind, MockGitLabApiClient,
};
use ah_local_db::{DEFAULT_TENANT_ID, TenantContext};
use ah_rest_server::gitlab_inbound::{
    ScriptedGitLabDispatcher, SingleGitLabClientResolver, install_to_org,
};

use crate::chat_matrix::{ChatMatrixAdapter, ChatMatrixContext};

const SIGNING_SECRET: &str = "test-gitlab-matrix-signing-secret";
const BOT_HANDLE: &str = "ah-bot";
const HUMAN_COMMENTER: &str = "matrix-alice";
const HUMAN_COMMENTER_ID: u64 = 42_001;

pub struct GitLabMatrixAdapter {
    project_seed: AtomicU64,
    issue_seed: AtomicU32,
    delivery_seed: AtomicU32,
}

impl GitLabMatrixAdapter {
    pub fn new() -> Self {
        Self {
            project_seed: AtomicU64::new(10_000),
            issue_seed: AtomicU32::new(7),
            delivery_seed: AtomicU32::new(1),
        }
    }

    fn next_project_id(&self) -> u64 {
        self.project_seed.fetch_add(1, Ordering::SeqCst)
    }

    fn next_issue(&self) -> u32 {
        self.issue_seed.fetch_add(1, Ordering::SeqCst)
    }

    fn next_delivery_id(&self) -> String {
        let n = self.delivery_seed.fetch_add(1, Ordering::SeqCst);
        format!("eeeeeeee-eeee-4eee-8eee-{n:012}")
    }
}

/// Copied from gitlab_m1.rs — kept distinct to avoid blast-radius on
/// existing tests. Returns the install's id, which its hook URL carries.
#[allow(clippy::too_many_arguments)]
async fn seed_install_and_binding(
    channel_store: &dyn ChannelStore,
    install_store: &ChatOrgInstallStore,
    project_store: &ChatProjectBindingStore,
    webhook_secret: &str,
    platform_base_url: &str,
    project_id: u64,
    workspace_id: &str,
    platform_org_id: &str,
) -> i64 {
    let tenant = TenantContext::default();
    let channel = channel_store
        .create(
            &tenant,
            &CreateChannelParams {
                channel_type: "gitlab".to_string(),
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

    let install = install_store
        .create(CreateOrgInstallParams {
            channel_id: channel.record.id.clone(),
            channel_type: "gitlab".to_string(),
            platform_org_id: platform_org_id.to_string(),
            platform_base_url: Some(platform_base_url.to_string()),
            access_token_enc: b"placeholder".to_vec(),
            org_id: DEFAULT_TENANT_ID.to_string(),
            installed_by_ah_user_id: "installer".to_string(),
            install_metadata: Some(serde_json::json!({
                "webhook_secret": webhook_secret,
                "signing_secret": SIGNING_SECRET,
                "group_access_token": "glpat-test-fixture",
                "bot_handle": BOT_HANDLE,
                "signature_scheme": "modern",
            })),
            enterprise_id: None,
        })
        .await
        .expect("create chat_org_installs row");

    project_store
        .create(CreateProjectBindingParams {
            channel_type: "gitlab".to_string(),
            platform_project_id: project_id.to_string(),
            platform_project_path: Some(format!("{platform_org_id}/repo")),
            org_id: DEFAULT_TENANT_ID.to_string(),
            workspace_id: workspace_id.to_string(),
            bound_by_ah_user_id: "installer".to_string(),
        })
        .await
        .expect("create chat_project_bindings row");
    install.id
}

/// The `extras` key holding the `chat_org_installs` id of the install a
/// context's deliveries go to (its hook URL carries it).
const HOOK_INSTALL_ID: &str = "hook_install_id";

fn sign_for_test(body: &[u8], now: i64) -> String {
    compute_signature(SIGNING_SECRET.as_bytes(), body, now)
}

/// Copied from gitlab_m1.rs — build a Note Hook envelope.
fn note_hook_envelope(project_id: u64, issue_iid: u32, body: &str) -> serde_json::Value {
    serde_json::json!({
        "object_kind": "note",
        "event_type": "note",
        "user": {
            "id": HUMAN_COMMENTER_ID,
            "username": HUMAN_COMMENTER,
            "name": "Alice Author",
        },
        "project": {
            "id": project_id,
            "path_with_namespace": format!("matrix-tenant/repo"),
        },
        "object_attributes": {
            "id": 999_000 + issue_iid as u64,
            "noteable_type": "Issue",
            "noteable_id": issue_iid,
            "note": body,
            "created_at": "2026-06-06 00:00:00 UTC",
        },
        "issue": {
            "id": 900_000 + issue_iid as u64,
            "iid": issue_iid,
            "title": "matrix issue",
            "state": "opened",
        },
    })
}

#[async_trait::async_trait]
impl ChatMatrixAdapter for GitLabMatrixAdapter {
    fn channel_type(&self) -> &'static str {
        "gitlab"
    }

    fn supports_fetch_thread(&self) -> bool {
        true
    }

    fn supports_self_hosted_base_url(&self) -> bool {
        true
    }

    async fn setup_install_with_binding(
        &self,
        state: &mut ah_rest_server::state::AppState,
        workspace_id: &str,
    ) -> ChatMatrixContext {
        let suffix = self.delivery_seed.load(Ordering::SeqCst);
        let webhook_secret = format!("wh-matrix-gitlab-{suffix}");
        let project_id = self.next_project_id();
        let hook_install_id = seed_install_and_binding(
            state.channel_store.as_ref(),
            state.chat_org_installs.as_ref(),
            state.chat_project_bindings.as_ref(),
            &webhook_secret,
            "https://gitlab.example.com",
            project_id,
            workspace_id,
            "matrix-tenant",
        )
        .await;

        let mock = Arc::new(MockGitLabApiClient::new());
        let dispatcher = ScriptedGitLabDispatcher::new("matrix scripted reply");
        state.gitlab_dispatcher = Some(dispatcher);
        state.gitlab_api_per_row = Some(Arc::new(SingleGitLabClientResolver {
            client: mock.clone(),
        }));

        let issue_iid = self.next_issue();
        let mut extras = HashMap::new();
        extras.insert("project_id".to_string(), project_id.to_string());
        extras.insert("issue_iid".to_string(), issue_iid.to_string());
        extras.insert(HOOK_INSTALL_ID.to_string(), hook_install_id.to_string());

        ChatMatrixContext {
            channel_type: "gitlab".to_string(),
            install_id: format!("gitlab-matrix-{suffix}"),
            platform_chat_or_project_id: project_id.to_string(),
            platform_user_id: HUMAN_COMMENTER.to_string(),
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
        let project_id: u64 = ctx
            .platform_chat_or_project_id
            .parse()
            .map_err(|_| anyhow::anyhow!("gitlab project_id parse"))?;
        let issue_iid: u32 = ctx.extras.get("issue_iid").and_then(|v| v.parse().ok()).unwrap_or(7);
        let env = note_hook_envelope(project_id, issue_iid, body);
        let hook_install_id: i64 = ctx
            .extras
            .get(HOOK_INSTALL_ID)
            .and_then(|v| v.parse().ok())
            .ok_or_else(|| anyhow::anyhow!("gitlab context has no hook install id"))?;
        post_webhook(
            addr,
            hook_install_id,
            &ctx.webhook_secret,
            &self.next_delivery_id(),
            &env,
        )
        .await
    }

    fn seed_thread_with_comments(&self, ctx: &ChatMatrixContext, count: usize) {
        let mock = ctx
            .mock_client
            .clone()
            .downcast::<MockGitLabApiClient>()
            .expect("gitlab mock downcast");
        let project_id: u64 = ctx.platform_chat_or_project_id.parse().expect("project_id parse");
        let issue_iid: u32 = ctx.extras.get("issue_iid").and_then(|v| v.parse().ok()).unwrap_or(7);
        let comments: Vec<ChatInboundMessage> = (0..count)
            .map(|i| ChatInboundMessage {
                channel_type: "gitlab".to_string(),
                platform_message_id: format!("c-{i}"),
                platform_chat_id: format!("{project_id}/{issue_iid}"),
                platform_user_id: HUMAN_COMMENTER.to_string(),
                author_display: Some(HUMAN_COMMENTER.to_string()),
                body: format!("matrix comment #{i}"),
                timestamp: 1_700_000_000 + i as i64,
                thread_ref: Some(format!("{project_id}/issues/{issue_iid}")),
            })
            .collect();
        let thread = BoundedThread {
            title: "matrix issue".to_string(),
            body: "the body".to_string(),
            comments,
            metadata: std::collections::HashMap::new(),
            latest_message: Some(format!("c-{}", count.saturating_sub(1))),
        };
        mock.set_thread(project_id, issue_iid, GitLabIssuableKind::Issue, thread);
    }

    async fn fetch_thread_comment_count(&self, ctx: &ChatMatrixContext) -> anyhow::Result<usize> {
        let mock = ctx
            .mock_client
            .clone()
            .downcast::<MockGitLabApiClient>()
            .map_err(|_| anyhow::anyhow!("gitlab mock downcast failed"))?;
        let project_id: u64 = ctx
            .platform_chat_or_project_id
            .parse()
            .map_err(|_| anyhow::anyhow!("project_id parse"))?;
        let issue_iid: u32 = ctx.extras.get("issue_iid").and_then(|v| v.parse().ok()).unwrap_or(7);
        let install = synthetic_install("matrix-tenant", "https://gitlab.example.com");
        let org = install_to_org(&install);
        let thread = mock
            .fetch_issue(&org, project_id, issue_iid)
            .await
            .map_err(|e| anyhow::anyhow!("gitlab fetch_issue failed: {e}"))?;
        Ok(thread.comments.len())
    }

    async fn outbound_count(&self, ctx: &ChatMatrixContext) -> usize {
        let primary = ctx
            .mock_client
            .clone()
            .downcast::<MockGitLabApiClient>()
            .ok()
            .map(|m| m.outbox().len())
            .unwrap_or(0);
        let secondary = ctx
            .mock_client_secondary
            .clone()
            .and_then(|m| m.downcast::<MockGitLabApiClient>().ok())
            .map(|m| m.outbox().len())
            .unwrap_or(0);
        primary + secondary
    }

    async fn lookup_bound_workspace(
        &self,
        state: &ah_rest_server::state::AppState,
        ctx: &ChatMatrixContext,
    ) -> Option<String> {
        let store = state.chat_project_bindings.clone();
        store
            .get_active("gitlab", &ctx.platform_chat_or_project_id)
            .await
            .ok()
            .flatten()
            .map(|b| b.workspace_id)
    }
}

fn synthetic_install(
    platform_org_id: &str,
    platform_base_url: &str,
) -> ah_bot_manager::ChatOrgInstall {
    ah_bot_manager::ChatOrgInstall {
        id: 1,
        channel_id: "channel-matrix".to_string(),
        channel_type: "gitlab".to_string(),
        platform_org_id: platform_org_id.to_string(),
        platform_base_url: Some(platform_base_url.to_string()),
        access_token_enc: b"placeholder".to_vec(),
        org_id: DEFAULT_TENANT_ID.to_string(),
        installed_by_ah_user_id: "installer".to_string(),
        installed_at: chrono::Utc::now().to_rfc3339(),
        revoked_at: None,
        install_metadata: Some(
            serde_json::json!({
                "bot_handle": BOT_HANDLE,
                "group_access_token": "glpat-test-fixture",
                "signature_scheme": "modern",
            })
            .to_string(),
        ),
        enterprise_id: None,
    }
}

/// Posts a delivery to the install's hook URL as the server registers it, the
/// only GitLab hook URL it serves:
/// `/api/v1/chat/gitlab/webhook/{install_id}/{secret}`.
async fn post_webhook(
    addr: SocketAddr,
    install_id: i64,
    webhook_secret: &str,
    delivery_id: &str,
    body: &serde_json::Value,
) -> anyhow::Result<()> {
    let body_bytes = serde_json::to_vec(body)?;
    let now = chrono::Utc::now().timestamp();
    let sig = sign_for_test(&body_bytes, now);
    let url = format!("http://{addr}/api/v1/chat/gitlab/webhook/{install_id}/{webhook_secret}");
    let resp = reqwest::Client::new()
        .post(&url)
        .header(GITLAB_SIGNATURE_HEADER, &sig)
        .header(GITLAB_DELIVERY_HEADER, delivery_id)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body_bytes)
        .send()
        .await?;
    let status = resp.status();
    anyhow::ensure!(status.is_success(), "gitlab webhook returned {}", status);
    Ok(())
}

// ---------------------------------------------------------------------------
// Self-hosted base URL fixture
// ---------------------------------------------------------------------------

/// Two-install fixture: seeds two GitLab installs on two different
/// `platform_base_url` values; returns both ctxs ready to fire
/// webhooks at.  The same `mock_client` is shared (per-row resolver is
/// `SingleGitLabClientResolver` for this matrix scope) — what matters
/// for the cross-tenant assertion is that the `base_url` recorded on
/// each post_note call matches the install that handled the webhook.
pub struct SelfHostedFixture {
    pub adapter_a: ChatMatrixContext,
    pub adapter_b: ChatMatrixContext,
    pub base_url_a: String,
    pub base_url_b: String,
}

impl GitLabMatrixAdapter {
    /// Set up two installs on two different base URLs.  Returns both
    /// matrix contexts + their base URLs.  The matrix test posts to
    /// each webhook and asserts the recorded base_url on each
    /// post_note call matches the installation that fielded the
    /// webhook.
    pub async fn setup_two_installs_for_self_hosted(
        &self,
        state: &mut ah_rest_server::state::AppState,
        workspace_a: &str,
        workspace_b: &str,
    ) -> SelfHostedFixture {
        let base_url_a = "https://gitlab.com".to_string();
        let base_url_b = "https://gitlab.acme.internal".to_string();
        let suffix = self.delivery_seed.load(Ordering::SeqCst);
        let webhook_secret_a = format!("wh-matrix-gitlab-a-{suffix}");
        let webhook_secret_b = format!("wh-matrix-gitlab-b-{suffix}");
        let project_a = self.next_project_id();
        let project_b = self.next_project_id();

        let hook_install_a = seed_install_and_binding(
            state.channel_store.as_ref(),
            state.chat_org_installs.as_ref(),
            state.chat_project_bindings.as_ref(),
            &webhook_secret_a,
            &base_url_a,
            project_a,
            workspace_a,
            "matrix-tenant-a",
        )
        .await;
        let hook_install_b = seed_install_and_binding(
            state.channel_store.as_ref(),
            state.chat_org_installs.as_ref(),
            state.chat_project_bindings.as_ref(),
            &webhook_secret_b,
            &base_url_b,
            project_b,
            workspace_b,
            "matrix-tenant-b",
        )
        .await;

        let mock = Arc::new(MockGitLabApiClient::new());
        let dispatcher = ScriptedGitLabDispatcher::new("matrix multi-base-url reply");
        state.gitlab_dispatcher = Some(dispatcher);
        state.gitlab_api_per_row = Some(Arc::new(SingleGitLabClientResolver {
            client: mock.clone(),
        }));

        let issue_a = self.next_issue();
        let issue_b = self.next_issue();
        let mut extras_a = HashMap::new();
        extras_a.insert("project_id".to_string(), project_a.to_string());
        extras_a.insert("issue_iid".to_string(), issue_a.to_string());
        extras_a.insert(HOOK_INSTALL_ID.to_string(), hook_install_a.to_string());
        let mut extras_b = HashMap::new();
        extras_b.insert("project_id".to_string(), project_b.to_string());
        extras_b.insert("issue_iid".to_string(), issue_b.to_string());
        extras_b.insert(HOOK_INSTALL_ID.to_string(), hook_install_b.to_string());

        SelfHostedFixture {
            adapter_a: ChatMatrixContext {
                channel_type: "gitlab".to_string(),
                install_id: format!("gitlab-matrix-a-{suffix}"),
                platform_chat_or_project_id: project_a.to_string(),
                platform_user_id: HUMAN_COMMENTER.to_string(),
                mock_client: mock.clone() as Arc<dyn std::any::Any + Send + Sync>,
                mock_client_secondary: None,
                signing_secret: SIGNING_SECRET.to_string(),
                webhook_secret: webhook_secret_a,
                workspace_id: workspace_a.to_string(),
                extras: extras_a,
            },
            adapter_b: ChatMatrixContext {
                channel_type: "gitlab".to_string(),
                install_id: format!("gitlab-matrix-b-{suffix}"),
                platform_chat_or_project_id: project_b.to_string(),
                platform_user_id: HUMAN_COMMENTER.to_string(),
                mock_client: mock as Arc<dyn std::any::Any + Send + Sync>,
                mock_client_secondary: None,
                signing_secret: SIGNING_SECRET.to_string(),
                webhook_secret: webhook_secret_b,
                workspace_id: workspace_b.to_string(),
                extras: extras_b,
            },
            base_url_a,
            base_url_b,
        }
    }
}
