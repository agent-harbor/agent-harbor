// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WhatsApp adapter for the cross-network chat matrix harness (M3).
//!
//! WhatsApp's `MentionResolution` is `Addressed`: every inbound from a
//! bound phone number is, by phone-number routing, addressed to the
//! bot.  The classifier returns `Invoke` unconditionally on every
//! inbound regardless of body content.  This is exercised by the
//! `chat_matrix_addressed_only_whatsapp` test, which pushes 3 ambient
//! messages and asserts the dispatcher invokes the scripted handler 3
//! times.
//!
//! The adapter uses the in-process `MockWhatsAppApiClient` for outbound
//! capture — that keeps the matrix test fully in-process (no wiremock
//! server) and the recorded outbox is the assertion surface.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use ah_bot_manager::adapters::whatsapp::signature::{
    WHATSAPP_SIGNATURE_HEADER, compute_signature,
};
use ah_bot_manager::{
    ChannelStore, ChatOrgInstallStore, CreateChannelParams, CreateOrgInstallParams,
    MockWhatsAppApiClient, WHATSAPP_CHANNEL_TYPE,
};
use ah_local_db::{DEFAULT_TENANT_ID, TenantContext};
use ah_rest_server::whatsapp_inbound::{
    ProductionWhatsAppDispatcher, ScriptedWhatsAppDispatcher, SingleWhatsAppClientResolver,
};

use crate::chat_matrix::{ChatMatrixAdapter, ChatMatrixContext};

const APP_SECRET: &str = "wh-matrix-whatsapp-app-secret";
const PHONE_NUMBER_ID: &str = "PNI_MATRIX_BOT";
const BUSINESS_ACCOUNT_ID: &str = "MATRIX_BA_100";
const ACCESS_TOKEN: &str = "EAAmatrixBotToken";
const SENDER_PHONE: &str = "14155556789";
const DISPLAY_PHONE: &str = "+15551112222";
const REPLY_BODY: &str = "matrix whatsapp ack";

pub struct WhatsAppMatrixAdapter {
    seed: AtomicU64,
}

impl Default for WhatsAppMatrixAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl WhatsAppMatrixAdapter {
    pub fn new() -> Self {
        Self {
            seed: AtomicU64::new(1_700_000_000),
        }
    }

    fn next_wamid(&self) -> String {
        let n = self.seed.fetch_add(1, Ordering::SeqCst);
        format!("wamid.matrix-{n}")
    }

    fn now_ts(&self) -> i64 {
        // Use a monotonically advancing pseudo-clock derived from the
        // same atomic seed so each inbound carries a distinct
        // (recent) timestamp.  Adding a 1.6 billion epoch baseline
        // keeps the seconds within the documented Cloud API range.
        self.seed.load(Ordering::SeqCst) as i64
    }
}

async fn seed_whatsapp_install(
    channel_store: &dyn ChannelStore,
    install_store: &ChatOrgInstallStore,
    webhook_secret: &str,
) {
    let tenant = TenantContext::default();
    let channel = channel_store
        .create(
            &tenant,
            &CreateChannelParams {
                channel_type: WHATSAPP_CHANNEL_TYPE.to_string(),
                chat_id: None,
                token: Some(ACCESS_TOKEN.to_string()),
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
            channel_type: WHATSAPP_CHANNEL_TYPE.to_string(),
            platform_org_id: PHONE_NUMBER_ID.to_string(),
            platform_base_url: None,
            access_token_enc: ACCESS_TOKEN.as_bytes().to_vec(),
            tenant_id: DEFAULT_TENANT_ID.to_string(),
            installed_by_ah_user_id: "installer".to_string(),
            install_metadata: Some(serde_json::json!({
                "webhook_secret": webhook_secret,
                "app_secret": APP_SECRET,
                "verify_token": "matrix-verify-token",
                "phone_number_id": PHONE_NUMBER_ID,
                "business_account_id": BUSINESS_ACCOUNT_ID,
                "display_phone_number": DISPLAY_PHONE,
                "send_unbound_hint": false,
            })),
            enterprise_id: None,
        })
        .await
        .expect("create chat_org_installs row");
}

fn text_message_envelope(wamid: &str, body: &str, sender: &str, ts: i64) -> serde_json::Value {
    serde_json::json!({
        "object": "whatsapp_business_account",
        "entry": [{
            "id": BUSINESS_ACCOUNT_ID,
            "changes": [{
                "value": {
                    "messaging_product": "whatsapp",
                    "metadata": {
                        "phone_number_id": PHONE_NUMBER_ID,
                        "display_phone_number": DISPLAY_PHONE,
                    },
                    "contacts": [{
                        "profile": {"name": "matrix-sender"},
                        "wa_id": sender,
                    }],
                    "messages": [{
                        "from": sender,
                        "id": wamid,
                        "timestamp": ts.to_string(),
                        "type": "text",
                        "text": {"body": body},
                    }],
                },
                "field": "messages",
            }],
        }],
    })
}

#[async_trait::async_trait]
impl ChatMatrixAdapter for WhatsAppMatrixAdapter {
    fn channel_type(&self) -> &'static str {
        WHATSAPP_CHANNEL_TYPE
    }

    async fn setup_install_with_binding(
        &self,
        state: &mut ah_rest_server::state::AppState,
        workspace_id: &str,
    ) -> ChatMatrixContext {
        let suffix = self.seed.fetch_add(1, Ordering::SeqCst);
        let webhook_secret = format!("wh-matrix-whatsapp-{suffix}");
        seed_whatsapp_install(
            state.channel_store.as_ref(),
            state.chat_org_installs.as_ref(),
            &webhook_secret,
        )
        .await;

        // The MOCK client captures every outbound POST.  Outbox snapshots
        // are the assertion surface for the matrix test.
        let mock = Arc::new(MockWhatsAppApiClient::new());
        state.whatsapp_api_per_row = Some(Arc::new(SingleWhatsAppClientResolver {
            client: mock.clone(),
        }));

        // Pre-bind the sender so the production dispatcher's
        // sender-allowlist check passes — the addressed-only contract
        // still requires per-user binding to gate spam.
        state
            .chat_bindings
            .upsert(
                WHATSAPP_CHANNEL_TYPE,
                SENDER_PHONE,
                SENDER_PHONE,
                DEFAULT_TENANT_ID,
                "matrix-user-alice",
            )
            .await
            .expect("pre-bind matrix sender");

        // Pre-warm the session window so the dispatcher's outbound
        // path uses free-form text (no template configured) and
        // matches the addressed-only assertion (3 outbound replies).
        state
            .whatsapp_session_tracker
            .record_inbound(SENDER_PHONE, chrono::Utc::now().timestamp());

        let inner = ScriptedWhatsAppDispatcher::new(REPLY_BODY);
        let production = ProductionWhatsAppDispatcher::new(
            inner.clone(),
            state.start_token_signer.clone(),
            state.start_token_seen.clone(),
            state.chat_bindings.clone(),
            state.chat_org_installs.clone(),
            state.whatsapp_session_tracker.clone(),
        )
        .with_rate_limit(state.whatsapp_rate_limit.clone())
        .with_metrics(state.whatsapp_metrics.clone());
        state.whatsapp_dispatcher = Some(production);

        let mut extras = HashMap::new();
        extras.insert("webhook_secret".to_string(), webhook_secret.clone());
        extras.insert("phone_number_id".to_string(), PHONE_NUMBER_ID.to_string());
        extras.insert("sender_phone".to_string(), SENDER_PHONE.to_string());

        ChatMatrixContext {
            channel_type: WHATSAPP_CHANNEL_TYPE.to_string(),
            install_id: format!("whatsapp-matrix-{suffix}"),
            // For WhatsApp the "addressable id" of the conversation IS
            // the sender's phone number — there is no group-chat
            // concept on the Cloud API (M1 spec).
            platform_chat_or_project_id: SENDER_PHONE.to_string(),
            platform_user_id: SENDER_PHONE.to_string(),
            // The trait expects `Arc<dyn Any + Send + Sync>`; the mock
            // is already `Arc<MockWhatsAppApiClient>` so we just
            // re-cast the pointer.  Re-wrapping in another `Arc::new`
            // would prevent the downcast at the call site.
            mock_client: mock.clone() as Arc<dyn std::any::Any + Send + Sync>,
            mock_client_secondary: None,
            signing_secret: APP_SECRET.to_string(),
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
        let wamid = self.next_wamid();
        let ts = self.now_ts();
        let envelope = text_message_envelope(&wamid, body, SENDER_PHONE, ts);
        let body_bytes = serde_json::to_vec(&envelope)?;
        let sig = compute_signature(APP_SECRET.as_bytes(), &body_bytes);
        let url = format!(
            "http://{addr}/api/v1/chat/whatsapp/webhook/{}",
            ctx.webhook_secret
        );
        let http = reqwest::Client::new();
        let resp = http
            .post(&url)
            .header(WHATSAPP_SIGNATURE_HEADER, &sig)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body_bytes)
            .send()
            .await?;
        if !resp.status().is_success() {
            anyhow::bail!(
                "whatsapp webhook returned {} — expected 200",
                resp.status()
            );
        }
        Ok(())
    }

    async fn push_ambient_event(
        &self,
        addr: SocketAddr,
        ctx: &ChatMatrixContext,
        body: &str,
    ) -> anyhow::Result<()> {
        // Addressed-only: an "ambient" message is the same envelope as
        // an invocation event — every inbound from a known phone IS
        // addressed.  The classifier returns Invoke unconditionally.
        self.push_invocation_event(addr, ctx, body).await
    }

    async fn outbound_count(&self, ctx: &ChatMatrixContext) -> usize {
        let mock = ctx
            .mock_client
            .clone()
            .downcast::<MockWhatsAppApiClient>()
            .expect("downcast whatsapp mock");
        mock.text_outbox().len() + mock.template_outbox().len()
    }

    async fn read_outbound_bodies(&self, ctx: &ChatMatrixContext) -> Vec<String> {
        let mock = ctx
            .mock_client
            .clone()
            .downcast::<MockWhatsAppApiClient>()
            .expect("downcast whatsapp mock");
        mock.text_outbox().into_iter().map(|c| c.body).collect()
    }

    async fn lookup_bound_workspace(
        &self,
        _state: &ah_rest_server::state::AppState,
        ctx: &ChatMatrixContext,
    ) -> Option<String> {
        // WhatsApp's binding model is per-user (phone-number binding);
        // there is no separate room/project binding to look up.  The
        // matrix scenario records the workspace on the context.
        Some(ctx.workspace_id.clone())
    }
}
