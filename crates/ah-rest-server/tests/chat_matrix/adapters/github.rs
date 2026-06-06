// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! GitHub adapter for the cross-network chat matrix harness.
//!
//! Copied helpers from `github_m1.rs` (and trimmed) — the matrix
//! harness deliberately keeps its own copy so per-network tests can
//! evolve without rippling here.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use ah_bot_manager::adapters::github::signature::{
    GITHUB_DELIVERY_HEADER, GITHUB_EVENT_HEADER, GITHUB_SIGNATURE_HEADER, compute_signature,
};
use ah_bot_manager::{
    BoundedThread, ChannelStore, ChatInboundMessage, ChatOrgInstallStore,
    ChatProjectBindingStore, CreateChannelParams, CreateOrgInstallParams,
    CreateProjectBindingParams, GitHubApiClient, MockGitHubApiClient,
};
use ah_local_db::{DEFAULT_TENANT_ID, TenantContext};
use ah_rest_server::github_inbound::{
    ScriptedGitHubDispatcher, SingleGitHubClientResolver, install_to_org,
};

use crate::chat_matrix::{ChatMatrixAdapter, ChatMatrixContext};

const SIGNING_SECRET: &str = "test-github-matrix-signing-secret";
const BOT_HANDLE: &str = "agent-harbor[bot]";
const ORG_LOGIN: &str = "matrix-acme";
const REPO_NAME: &str = "matrix-demo";
const REPO_ID: u64 = 12_345;
const INSTALLATION_ID: u64 = 99;
const HUMAN_COMMENTER: &str = "matrix-alice";

pub struct GitHubMatrixAdapter {
    issue_seed: AtomicU32,
    delivery_seed: AtomicU32,
}

impl GitHubMatrixAdapter {
    pub fn new() -> Self {
        Self {
            issue_seed: AtomicU32::new(7),
            delivery_seed: AtomicU32::new(1),
        }
    }

    fn next_issue(&self) -> u32 {
        self.issue_seed.fetch_add(1, Ordering::SeqCst)
    }

    fn next_delivery_id(&self) -> String {
        let n = self.delivery_seed.fetch_add(1, Ordering::SeqCst);
        format!("dddddddd-dddd-4ddd-8ddd-{n:012}")
    }
}

/// Copied from github_m1.rs — kept distinct to avoid blast-radius on
/// existing tests.
async fn seed_github_install_and_binding(
    channel_store: &dyn ChannelStore,
    install_store: &ChatOrgInstallStore,
    project_store: &ChatProjectBindingStore,
    webhook_secret: &str,
    workspace_id: &str,
) {
    let tenant = TenantContext::default();
    let channel = channel_store
        .create(
            &tenant,
            &CreateChannelParams {
                channel_type: "github".to_string(),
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
            channel_type: "github".to_string(),
            platform_org_id: ORG_LOGIN.to_string(),
            platform_base_url: None,
            access_token_enc: b"placeholder".to_vec(),
            tenant_id: DEFAULT_TENANT_ID.to_string(),
            installed_by_ah_user_id: "installer".to_string(),
            install_metadata: Some(serde_json::json!({
                "webhook_secret": webhook_secret,
                "signing_secret": SIGNING_SECRET,
                "installation_id": INSTALLATION_ID,
                "bot_handle": BOT_HANDLE,
            })),
            enterprise_id: None,
        })
        .await
        .expect("create chat_org_installs row");

    project_store
        .create(CreateProjectBindingParams {
            channel_type: "github".to_string(),
            platform_project_id: REPO_ID.to_string(),
            platform_project_path: Some(format!("{ORG_LOGIN}/{REPO_NAME}")),
            tenant_id: DEFAULT_TENANT_ID.to_string(),
            workspace_id: workspace_id.to_string(),
            bound_by_ah_user_id: "installer".to_string(),
        })
        .await
        .expect("create chat_project_bindings row");
}

fn sign_for_test(body: &[u8]) -> String {
    compute_signature(SIGNING_SECRET.as_bytes(), body)
}

/// Copied from github_m1.rs — build an issue_comment envelope.
fn issue_comment_envelope(issue_number: u32, body: &str) -> serde_json::Value {
    serde_json::json!({
        "action": "created",
        "repository": {
            "id": REPO_ID,
            "name": REPO_NAME,
            "owner": { "login": ORG_LOGIN },
            "full_name": format!("{ORG_LOGIN}/{REPO_NAME}"),
        },
        "issue": {
            "number": issue_number,
            "title": "matrix issue",
        },
        "comment": {
            "id": 555_000 + issue_number as u64,
            "body": body,
            "user": { "login": HUMAN_COMMENTER },
            "created_at": "2026-06-06T00:00:00Z",
        },
        "installation": { "id": INSTALLATION_ID },
        "sender": { "login": HUMAN_COMMENTER },
    })
}

#[async_trait::async_trait]
impl ChatMatrixAdapter for GitHubMatrixAdapter {
    fn channel_type(&self) -> &'static str {
        "github"
    }

    fn supports_fetch_thread(&self) -> bool {
        true
    }

    async fn setup_install_with_binding(
        &self,
        state: &mut ah_rest_server::state::AppState,
        workspace_id: &str,
    ) -> ChatMatrixContext {
        let webhook_secret = format!(
            "wh-matrix-github-{}",
            self.delivery_seed.load(Ordering::SeqCst)
        );
        seed_github_install_and_binding(
            state.channel_store.as_ref(),
            state.chat_org_installs.as_ref(),
            state.chat_project_bindings.as_ref(),
            &webhook_secret,
            workspace_id,
        )
        .await;

        let mock = Arc::new(MockGitHubApiClient::new());
        let dispatcher = ScriptedGitHubDispatcher::new("matrix scripted reply");
        state.github_dispatcher = Some(dispatcher);
        state.github_api_per_row = Some(Arc::new(SingleGitHubClientResolver {
            client: mock.clone(),
        }));

        let issue_number = self.next_issue();
        let mut extras = HashMap::new();
        extras.insert("issue_number".to_string(), issue_number.to_string());
        extras.insert("repo_owner".to_string(), ORG_LOGIN.to_string());
        extras.insert("repo_name".to_string(), REPO_NAME.to_string());

        ChatMatrixContext {
            channel_type: "github".to_string(),
            install_id: format!("github-matrix-{INSTALLATION_ID}"),
            platform_chat_or_project_id: REPO_ID.to_string(),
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
        let issue_number: u32 = ctx
            .extras
            .get("issue_number")
            .and_then(|v| v.parse().ok())
            .unwrap_or(7);
        let env = issue_comment_envelope(issue_number, body);
        post_webhook(
            addr,
            &ctx.webhook_secret,
            &self.next_delivery_id(),
            "issue_comment",
            &env,
        )
        .await
    }

    fn seed_thread_with_comments(&self, ctx: &ChatMatrixContext, count: usize) {
        let mock = ctx
            .mock_client
            .clone()
            .downcast::<MockGitHubApiClient>()
            .expect("github mock downcast");
        let issue_number: u32 = ctx
            .extras
            .get("issue_number")
            .and_then(|v| v.parse().ok())
            .unwrap_or(7);
        let comments: Vec<ChatInboundMessage> = (0..count)
            .map(|i| ChatInboundMessage {
                channel_type: "github".to_string(),
                platform_message_id: format!("c-{i}"),
                platform_chat_id: format!("{}/{}/{}", ORG_LOGIN, REPO_NAME, issue_number),
                platform_user_id: HUMAN_COMMENTER.to_string(),
                author_display: Some(HUMAN_COMMENTER.to_string()),
                body: format!("matrix comment #{i}"),
                timestamp: 1_700_000_000 + i as i64,
                thread_ref: Some(format!("{}/{}/issues/{}", ORG_LOGIN, REPO_NAME, issue_number)),
            })
            .collect();
        let thread = BoundedThread {
            title: "matrix issue".to_string(),
            body: "the body".to_string(),
            comments,
            metadata: std::collections::HashMap::new(),
            latest_message: Some(format!("c-{}", count.saturating_sub(1))),
        };
        mock.set_thread(ORG_LOGIN, REPO_NAME, issue_number, thread);
    }

    async fn fetch_thread_comment_count(
        &self,
        ctx: &ChatMatrixContext,
    ) -> anyhow::Result<usize> {
        let mock = ctx
            .mock_client
            .clone()
            .downcast::<MockGitHubApiClient>()
            .map_err(|_| anyhow::anyhow!("github mock downcast failed"))?;
        let issue_number: u32 = ctx
            .extras
            .get("issue_number")
            .and_then(|v| v.parse().ok())
            .unwrap_or(7);
        // Build a synthetic ChatOrgInstall + OrgInstall for the fetch.
        // The mock ignores most fields — we only need the call-shape
        // contract.
        let install = ah_bot_manager::ChatOrgInstall {
            id: 1,
            channel_id: "channel-matrix".to_string(),
            channel_type: "github".to_string(),
            platform_org_id: ORG_LOGIN.to_string(),
            platform_base_url: None,
            access_token_enc: b"placeholder".to_vec(),
            tenant_id: DEFAULT_TENANT_ID.to_string(),
            installed_by_ah_user_id: "installer".to_string(),
            installed_at: chrono::Utc::now().to_rfc3339(),
            revoked_at: None,
            install_metadata: Some(
                serde_json::json!({ "bot_handle": BOT_HANDLE }).to_string(),
            ),
            enterprise_id: None,
        };
        let org = install_to_org(&install);
        let thread = mock
            .fetch_issue(&org, ORG_LOGIN, REPO_NAME, issue_number)
            .await
            .map_err(|e| anyhow::anyhow!("github fetch_issue failed: {e}"))?;
        Ok(thread.comments.len())
    }

    async fn outbound_count(&self, ctx: &ChatMatrixContext) -> usize {
        if let Ok(mock) = ctx.mock_client.clone().downcast::<MockGitHubApiClient>() {
            mock.outbox().len() + mock.pr_review_outbox().len()
        } else {
            0
        }
    }

    async fn read_outbound_bodies(&self, ctx: &ChatMatrixContext) -> Vec<String> {
        if let Ok(mock) = ctx.mock_client.clone().downcast::<MockGitHubApiClient>() {
            mock.outbox().iter().map(|c| c.body.clone()).collect()
        } else {
            Vec::new()
        }
    }

    async fn lookup_bound_workspace(
        &self,
        state: &ah_rest_server::state::AppState,
        ctx: &ChatMatrixContext,
    ) -> Option<String> {
        // GitHub's binding lives in chat_project_bindings.
        let store = state.chat_project_bindings.clone();
        store
            .get_active("github", &ctx.platform_chat_or_project_id)
            .await
            .ok()
            .flatten()
            .map(|b| b.workspace_id)
    }
}

async fn post_webhook(
    addr: SocketAddr,
    webhook_secret: &str,
    delivery_id: &str,
    event_name: &str,
    body: &serde_json::Value,
) -> anyhow::Result<()> {
    let body_bytes = serde_json::to_vec(body)?;
    let sig = sign_for_test(&body_bytes);
    let url = format!("http://{addr}/api/v1/chat/github/webhook/{webhook_secret}");
    let resp = reqwest::Client::new()
        .post(&url)
        .header(GITHUB_SIGNATURE_HEADER, &sig)
        .header(GITHUB_DELIVERY_HEADER, delivery_id)
        .header(GITHUB_EVENT_HEADER, event_name)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body_bytes)
        .send()
        .await?;
    let status = resp.status();
    anyhow::ensure!(status.is_success(), "github webhook returned {}", status);
    Ok(())
}
