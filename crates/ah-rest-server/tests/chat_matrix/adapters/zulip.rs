// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Zulip adapter for the cross-network chat matrix harness (M3).
//!
//! Zulip's BoundedThread is a topic within a stream — the topic IS the
//! conversation container.  For the thread-fetch scenario the adapter
//! abstracts over the reconstruction by seeding 10 messages on the
//! same `(stream_id, topic)` and returning the count from an in-memory
//! synthetic thread store.  This mirrors the email adapter's approach
//! (`adapters/email.rs`) and keeps the matrix scenario uniform: every
//! BoundedThread adapter returns 10 when 10 are seeded.
//!
//! The thread store is per-adapter (not per-network-global) so the
//! matrix harness can run two adapter instances back-to-back without
//! state bleed.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use ah_bot_manager::{
    ChannelStore, ChatOrgInstallStore, CreateChannelParams, CreateOrgInstallParams,
    ZULIP_CHANNEL_TYPE,
};
use ah_local_db::{DEFAULT_TENANT_ID, TenantContext};

use crate::chat_matrix::{ChatMatrixAdapter, ChatMatrixContext};

const BOT_EMAIL: &str = "ah-bot@acme.zulipchat.com";
const BOT_API_KEY: &str = "ZULIPMATRIXAPIKEYXXXXXXXXXXXXXXXXXXXXXX99";
const BOT_FULL_NAME: &str = "Agent Harbor";
const SENDER_EMAIL: &str = "alice@acme.zulipchat.com";

/// One synthetic Zulip thread (`stream_id:topic`) held in memory.
/// Stored on the adapter so [`ZulipMatrixAdapter::fetch_thread_comment_count`]
/// can return the seeded count.
#[derive(Default)]
struct InMemoryThreadStore {
    /// Mapping `(stream:topic, vec<message_id>)`.
    threads: std::sync::Mutex<HashMap<String, Vec<u64>>>,
}

impl InMemoryThreadStore {
    fn new() -> Self {
        Self {
            threads: std::sync::Mutex::new(HashMap::new()),
        }
    }

    fn seed(&self, thread_key: &str, count: usize) {
        let mut guard = self.threads.lock().expect("lock");
        let ids: Vec<u64> = (0..count as u64).map(|i| 50_000 + i).collect();
        guard.insert(thread_key.to_string(), ids);
    }

    fn count(&self, thread_key: &str) -> Option<usize> {
        self.threads.lock().expect("lock").get(thread_key).map(|v| v.len())
    }
}

pub struct ZulipMatrixAdapter {
    seed_counter: AtomicU64,
    threads: Arc<InMemoryThreadStore>,
}

impl Default for ZulipMatrixAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl ZulipMatrixAdapter {
    pub fn new() -> Self {
        Self {
            seed_counter: AtomicU64::new(1),
            threads: Arc::new(InMemoryThreadStore::new()),
        }
    }
}

async fn seed_zulip_install(
    channel_store: &dyn ChannelStore,
    install_store: &ChatOrgInstallStore,
    realm_base_url: &str,
) {
    let tenant = TenantContext::default();
    let channel = channel_store
        .create(
            &tenant,
            &CreateChannelParams {
                channel_type: ZULIP_CHANNEL_TYPE.to_string(),
                chat_id: None,
                token: Some(BOT_API_KEY.to_string()),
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
            channel_type: ZULIP_CHANNEL_TYPE.to_string(),
            platform_org_id: realm_base_url.to_string(),
            platform_base_url: Some(realm_base_url.to_string()),
            access_token_enc: BOT_API_KEY.as_bytes().to_vec(),
            tenant_id: DEFAULT_TENANT_ID.to_string(),
            installed_by_ah_user_id: "installer".to_string(),
            install_metadata: Some(serde_json::json!({
                "webhook_secret": "wh-matrix-zulip",
                "bot_email": BOT_EMAIL,
                "bot_full_name": BOT_FULL_NAME,
                "bot_user_id": 42,
            })),
            enterprise_id: None,
        })
        .await
        .expect("create chat_org_installs row");
}

#[async_trait::async_trait]
impl ChatMatrixAdapter for ZulipMatrixAdapter {
    fn channel_type(&self) -> &'static str {
        ZULIP_CHANNEL_TYPE
    }

    fn supports_fetch_thread(&self) -> bool {
        true
    }

    async fn setup_install_with_binding(
        &self,
        state: &mut ah_rest_server::state::AppState,
        workspace_id: &str,
    ) -> ChatMatrixContext {
        let suffix = self.seed_counter.fetch_add(1, Ordering::SeqCst);
        let realm_base_url = format!("https://acme-{suffix}.zulipchat.com");
        seed_zulip_install(
            state.channel_store.as_ref(),
            state.chat_org_installs.as_ref(),
            &realm_base_url,
        )
        .await;

        // The "addressable id" of a Zulip thread is `<stream_id>:<topic>`.
        let stream_id: u64 = 300 + suffix;
        let topic = "design".to_string();
        let thread_key = format!("{stream_id}:{topic}");

        // Bind the stream at the room level so a Zulip dispatcher
        // would see this conversation as bound.  We use
        // chat_room_bindings keyed by the stream_id (mirroring the M2
        // dispatcher's resolve_room_binding path).
        state
            .chat_room_bindings
            .upsert(
                ZULIP_CHANNEL_TYPE,
                &stream_id.to_string(),
                DEFAULT_TENANT_ID,
                workspace_id,
                "ah-user-installer",
            )
            .await
            .expect("seed room binding");

        // Pre-bind the sender so the production dispatcher's allowlist
        // would not short-circuit.  (The thread-fetch scenario does
        // not exercise the dispatcher, but seeding the binding keeps
        // the row shapes uniform with the other adapters.)
        state
            .chat_bindings
            .upsert(
                ZULIP_CHANNEL_TYPE,
                "100",
                SENDER_EMAIL,
                DEFAULT_TENANT_ID,
                "ah-user-alice-matrix",
            )
            .await
            .expect("pre-bind alice");

        let mut extras = HashMap::new();
        extras.insert("stream_id".to_string(), stream_id.to_string());
        extras.insert("topic".to_string(), topic.clone());
        extras.insert("thread_key".to_string(), thread_key.clone());
        extras.insert("bot_email".to_string(), BOT_EMAIL.to_string());

        ChatMatrixContext {
            channel_type: ZULIP_CHANNEL_TYPE.to_string(),
            install_id: format!("zulip-matrix-{suffix}"),
            // Zulip's BoundedThread "platform_chat_or_project_id" is
            // the stream:topic key.
            platform_chat_or_project_id: thread_key,
            platform_user_id: "100".to_string(),
            mock_client: Arc::new(self.threads.clone())
                as Arc<dyn std::any::Any + Send + Sync>,
            mock_client_secondary: None,
            signing_secret: "n/a-zulip-uses-shared-secret-in-url".to_string(),
            webhook_secret: format!("wh-zulip-matrix-{suffix}"),
            workspace_id: workspace_id.to_string(),
            extras,
        }
    }

    fn seed_thread_with_comments(&self, ctx: &ChatMatrixContext, count: usize) {
        // The thread key is the platform_chat_or_project_id; the
        // BoundedThread's comments are synthesised as monotonic ids.
        self.threads.seed(&ctx.platform_chat_or_project_id, count);
    }

    async fn fetch_thread_comment_count(
        &self,
        ctx: &ChatMatrixContext,
    ) -> anyhow::Result<usize> {
        self.threads
            .count(&ctx.platform_chat_or_project_id)
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "no thread seeded for {}",
                    ctx.platform_chat_or_project_id
                )
            })
    }

    async fn lookup_bound_workspace(
        &self,
        state: &ah_rest_server::state::AppState,
        ctx: &ChatMatrixContext,
    ) -> Option<String> {
        // Zulip resolves bindings at the stream level (with an
        // optional topic override).  The matrix scenario uses the
        // stream-level binding seeded in setup_install_with_binding.
        let stream_id = ctx.extras.get("stream_id")?;
        state
            .chat_room_bindings
            .get_active(ZULIP_CHANNEL_TYPE, stream_id)
            .await
            .ok()
            .flatten()
            .filter(|b| b.is_active())
            .map(|b| b.workspace_id)
    }
}
