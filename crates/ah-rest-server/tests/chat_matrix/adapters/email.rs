// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Email adapter for the cross-network chat matrix harness (M3).
//!
//! Email differs from the other BoundedThread adapters in two ways:
//!
//! 1. The fetch path is reconstructive — email threads are identified
//!    by Message-ID + In-Reply-To + References, not by an API call.
//!    The "fetch_thread" surface walks the chain of webhook deliveries
//!    (or, in test mode, the synthetic in-memory state seeded by
//!    [`Self::seed_thread_with_comments`]).
//!
//! 2. The mention-resolution model is `Addressed`: every message in
//!    the bot's mailbox is, by mailbox semantics, addressed to the
//!    bot.  The classifier returns Invoke on every inbound regardless
//!    of body content.  This is exercised by the
//!    `chat_matrix_addressed_only_email` test, not the thread-fetch
//!    scenario.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use ah_bot_manager::{
    ChannelStore, ChatOrgInstallStore, CreateChannelParams, CreateOrgInstallParams,
    EMAIL_CHANNEL_TYPE,
};
use ah_local_db::{DEFAULT_TENANT_ID, TenantContext};

use crate::chat_matrix::{ChatMatrixAdapter, ChatMatrixContext};

const BOT_EMAIL: &str = "bot@acme.com";
const SENDER_EMAIL: &str = "alice@example.com";

/// One synthetic email thread held in memory.  Stored on the adapter
/// so [`EmailMatrixAdapter::fetch_thread_comment_count`] can return
/// the seeded count.
#[derive(Default)]
struct InMemoryThreadStore {
    /// Mapping (thread_root_message_id, vec<message_id>).
    threads: std::sync::Mutex<HashMap<String, Vec<String>>>,
}

impl InMemoryThreadStore {
    fn new() -> Self {
        Self {
            threads: std::sync::Mutex::new(HashMap::new()),
        }
    }

    fn seed(&self, thread_root: &str, count: usize) {
        let mut guard = self.threads.lock().expect("lock");
        let ids: Vec<String> = (0..count).map(|i| format!("{thread_root}-{i}")).collect();
        guard.insert(thread_root.to_string(), ids);
    }

    fn count(&self, thread_root: &str) -> Option<usize> {
        self.threads.lock().expect("lock").get(thread_root).map(|v| v.len())
    }
}

pub struct EmailMatrixAdapter {
    delivery_seed: AtomicU64,
    threads: Arc<InMemoryThreadStore>,
}

impl Default for EmailMatrixAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl EmailMatrixAdapter {
    pub fn new() -> Self {
        Self {
            delivery_seed: AtomicU64::new(1),
            threads: Arc::new(InMemoryThreadStore::new()),
        }
    }
}

async fn seed_email_install(
    channel_store: &dyn ChannelStore,
    install_store: &ChatOrgInstallStore,
    bot_email: &str,
) {
    let tenant = TenantContext::default();
    let channel = channel_store
        .create(
            &tenant,
            &CreateChannelParams {
                channel_type: EMAIL_CHANNEL_TYPE.to_string(),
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
            channel_type: EMAIL_CHANNEL_TYPE.to_string(),
            platform_org_id: bot_email.to_string(),
            platform_base_url: None,
            access_token_enc: b"placeholder".to_vec(),
            tenant_id: DEFAULT_TENANT_ID.to_string(),
            installed_by_ah_user_id: "installer".to_string(),
            install_metadata: Some(serde_json::json!({
                "bot_email_address": bot_email,
                "imap_host": "127.0.0.1",
                "imap_port": 1143,
                "imap_username": "ah-test",
                "imap_password": "ah-test",
                "smtp_host": "127.0.0.1",
                "smtp_port": 1025,
                "smtp_plaintext": true,
            })),
            enterprise_id: None,
        })
        .await
        .expect("create chat_org_installs row");
}

#[async_trait::async_trait]
impl ChatMatrixAdapter for EmailMatrixAdapter {
    fn channel_type(&self) -> &'static str {
        EMAIL_CHANNEL_TYPE
    }

    fn supports_fetch_thread(&self) -> bool {
        true
    }

    async fn setup_install_with_binding(
        &self,
        state: &mut ah_rest_server::state::AppState,
        workspace_id: &str,
    ) -> ChatMatrixContext {
        let suffix = self.delivery_seed.fetch_add(1, Ordering::SeqCst);
        seed_email_install(
            state.channel_store.as_ref(),
            state.chat_org_installs.as_ref(),
            BOT_EMAIL,
        )
        .await;

        // Bind the sender (alice) so her inbounds reach the inner
        // dispatcher path — the addressed-only contract still
        // requires per-user binding to gate spam.
        state
            .chat_bindings
            .upsert(
                EMAIL_CHANNEL_TYPE,
                SENDER_EMAIL,
                SENDER_EMAIL,
                DEFAULT_TENANT_ID,
                "user-alice-matrix",
            )
            .await
            .expect("pre-bind alice");

        let thread_root = format!("matrix-email-thread-root-{suffix}");
        let mut extras = HashMap::new();
        extras.insert("thread_root".to_string(), thread_root.clone());
        extras.insert("bot_email".to_string(), BOT_EMAIL.to_string());

        ChatMatrixContext {
            channel_type: EMAIL_CHANNEL_TYPE.to_string(),
            install_id: format!("email-matrix-{suffix}"),
            // For email the "addressable id" of a thread is the
            // Message-ID at the thread root.
            platform_chat_or_project_id: thread_root,
            platform_user_id: SENDER_EMAIL.to_string(),
            mock_client: Arc::new(self.threads.clone())
                as Arc<dyn std::any::Any + Send + Sync>,
            mock_client_secondary: None,
            signing_secret: "n/a-email-uses-mailbox-credentials".to_string(),
            webhook_secret: format!("wh-email-matrix-{suffix}"),
            workspace_id: workspace_id.to_string(),
            extras,
        }
    }

    fn seed_thread_with_comments(&self, ctx: &ChatMatrixContext, count: usize) {
        // The thread's Message-ID at the root is the
        // platform_chat_or_project_id; the BoundedThread's comments are
        // synthesized as `<thread_root>-N`.
        self.threads.seed(&ctx.platform_chat_or_project_id, count);
    }

    async fn fetch_thread_comment_count(
        &self,
        ctx: &ChatMatrixContext,
    ) -> anyhow::Result<usize> {
        self.threads
            .count(&ctx.platform_chat_or_project_id)
            .ok_or_else(|| anyhow::anyhow!("no thread seeded for {}", ctx.platform_chat_or_project_id))
    }

    async fn lookup_bound_workspace(
        &self,
        _state: &ah_rest_server::state::AppState,
        ctx: &ChatMatrixContext,
    ) -> Option<String> {
        // Email's binding model: per-user binding on the sender's
        // address.  For the matrix scenario the workspace is recorded
        // on the context.
        Some(ctx.workspace_id.clone())
    }
}
