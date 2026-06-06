// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Telegram adapter for the cross-network chat matrix harness.
//!
//! Copied helpers from `chat_rooms.rs` (and trimmed) — the matrix
//! harness deliberately keeps its own copy so per-network tests can
//! evolve without rippling here.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use ah_bot_manager::{
    Chat, ChatBindingStore, ChatRoomBindingStore, Message, MockTelegramApiClient,
    TelegramApiClient, Update, User,
};
use ah_rest_server::channel_inbound::{WorkspaceChoice, WorkspaceListLookup};

use crate::chat_matrix::{ChatMatrixAdapter, ChatMatrixContext};

/// Workspace list that returns a fixed list — used for Flow B.
/// Copied from slack_m3.rs / chat_rooms.rs pattern.
struct FixedWorkspaceList {
    choices: Vec<WorkspaceChoice>,
}

impl WorkspaceListLookup for FixedWorkspaceList {
    fn list_workspaces<'a>(
        &'a self,
        _ah_user_id: &'a str,
        _channel_type: &'a str,
        _platform_user_id: &'a str,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = Result<Vec<WorkspaceChoice>, anyhow::Error>>
                + Send
                + 'a,
        >,
    > {
        let choices = self.choices.clone();
        Box::pin(async move { Ok(choices) })
    }
}

pub struct TelegramMatrixAdapter {
    /// Distinct chat-id space per adapter instance, so two matrix
    /// scenarios can share the same DB process without colliding.
    chat_id_seed: AtomicI64,
    /// Distinct update-id space — Telegram's de-dup is per-update id.
    update_id_seed: AtomicI64,
}

impl TelegramMatrixAdapter {
    pub fn new() -> Self {
        Self {
            chat_id_seed: AtomicI64::new(-100_900_000),
            update_id_seed: AtomicI64::new(1),
        }
    }

    fn next_chat_id(&self) -> i64 {
        self.chat_id_seed.fetch_sub(1, Ordering::SeqCst)
    }

    fn next_update_id(&self) -> i64 {
        self.update_id_seed.fetch_add(1, Ordering::SeqCst)
    }

    /// Shared setup: install the platform-bot mock + seed the user's
    /// private DM binding.  Leaves the group room UNBOUND.
    async fn setup_common(
        &self,
        state: &mut ah_rest_server::state::AppState,
    ) -> ChatMatrixContext {
        let mock = Arc::new(MockTelegramApiClient::new());
        mock.set_identity(ah_bot_manager::BotIdentity {
            id: 99,
            username: "AgentHarborBot".to_string(),
        });
        state.platform_telegram_client = Some(mock.clone() as Arc<dyn TelegramApiClient>);

        let chat_id = self.next_chat_id();
        let platform_user_id: i64 = 5005 + chat_id.abs() % 1000;

        let bindings: Arc<ChatBindingStore> = state.chat_bindings.clone();
        let ah_user_id = format!("ah-user-{platform_user_id}");
        let private_chat_id = 8000 + platform_user_id;
        bindings
            .upsert(
                "telegram",
                &platform_user_id.to_string(),
                &private_chat_id.to_string(),
                ah_local_db::DEFAULT_TENANT_ID,
                &ah_user_id,
            )
            .await
            .expect("seed private user binding");

        let mut extras = std::collections::HashMap::new();
        extras.insert("ah_user_id".to_string(), ah_user_id);
        extras.insert("private_chat_id".to_string(), private_chat_id.to_string());

        ChatMatrixContext {
            channel_type: "telegram".to_string(),
            install_id: "telegram-platform-bot".to_string(),
            platform_chat_or_project_id: chat_id.to_string(),
            platform_user_id: platform_user_id.to_string(),
            mock_client: mock as Arc<dyn std::any::Any + Send + Sync>,
            mock_client_secondary: None,
            signing_secret: String::new(),
            webhook_secret: String::new(),
            workspace_id: String::new(),
            extras,
        }
    }
}

/// Copied from chat_rooms.rs — kept distinct to avoid blast-radius on
/// existing tests.
fn push_group_message(
    mock: &MockTelegramApiClient,
    update_id: i64,
    message_id: i64,
    chat_id: i64,
    user_id: i64,
    username: &str,
    text: &str,
) {
    mock.push_update(Update {
        update_id,
        message: Some(Message {
            message_id,
            from: Some(User {
                id: user_id,
                is_bot: Some(false),
                username: Some(username.to_string()),
                ..Default::default()
            }),
            chat: Chat {
                id: chat_id,
                r#type: Some("group".to_string()),
            },
            date: 1700000000 + update_id as u64,
            text: Some(text.to_string()),
            ..Default::default()
        }),
    });
}

#[async_trait::async_trait]
impl ChatMatrixAdapter for TelegramMatrixAdapter {
    fn channel_type(&self) -> &'static str {
        "telegram"
    }

    fn supports_flow_b(&self) -> bool {
        true
    }

    async fn setup_install_with_binding(
        &self,
        state: &mut ah_rest_server::state::AppState,
        workspace_id: &str,
    ) -> ChatMatrixContext {
        let mut ctx = self.setup_common(state).await;
        // Pre-bind the room so the attention scenario routes through to
        // the dispatcher.
        let chat_id: i64 = ctx
            .platform_chat_or_project_id
            .parse()
            .expect("chat id parsed");
        let ah_user_id = ctx.extras.get("ah_user_id").cloned().unwrap_or_default();
        let room_store: Arc<ChatRoomBindingStore> = state.chat_room_bindings.clone();
        room_store
            .upsert(
                "telegram",
                &chat_id.to_string(),
                ah_local_db::DEFAULT_TENANT_ID,
                workspace_id,
                &ah_user_id,
            )
            .await
            .expect("seed room binding");
        ctx.workspace_id = workspace_id.to_string();
        ctx
    }

    async fn setup_install_for_flow_b(
        &self,
        state: &mut ah_rest_server::state::AppState,
        workspaces: Vec<(String, String)>,
    ) -> ChatMatrixContext {
        // Inject the workspace list onto the AppState before the
        // server starts; the dispatcher reads it from there.
        let choices: Vec<WorkspaceChoice> = workspaces
            .into_iter()
            .map(|(workspace_id, display_name)| WorkspaceChoice {
                tenant_id: ah_local_db::DEFAULT_TENANT_ID.to_string(),
                workspace_id,
                display_name,
            })
            .collect();
        state.chat_workspace_list = Some(
            Arc::new(FixedWorkspaceList { choices }) as Arc<dyn WorkspaceListLookup>,
        );
        self.setup_common(state).await
    }

    async fn push_invocation_event(
        &self,
        _addr: SocketAddr,
        ctx: &ChatMatrixContext,
        body: &str,
    ) -> anyhow::Result<()> {
        let mock = ctx
            .mock_client
            .clone()
            .downcast::<MockTelegramApiClient>()
            .map_err(|_| anyhow::anyhow!("telegram mock downcast failed"))?;
        let chat_id: i64 = ctx
            .platform_chat_or_project_id
            .parse()
            .map_err(|_| anyhow::anyhow!("telegram chat_id parse"))?;
        let user_id: i64 = ctx
            .platform_user_id
            .parse()
            .map_err(|_| anyhow::anyhow!("telegram user_id parse"))?;
        let upd = self.next_update_id();
        push_group_message(&mock, upd, 1000 + upd, chat_id, user_id, "alice", body);
        Ok(())
    }

    async fn push_ambient_event(
        &self,
        addr: SocketAddr,
        ctx: &ChatMatrixContext,
        body: &str,
    ) -> anyhow::Result<()> {
        // Ambient text is the same path through push_update; the
        // attention classifier inspects the message text.
        self.push_invocation_event(addr, ctx, body).await
    }

    async fn push_bare_connect(
        &self,
        addr: SocketAddr,
        ctx: &ChatMatrixContext,
    ) -> anyhow::Result<()> {
        // The Flow B fixture sets up a private binding but does NOT
        // pre-bind the room.  We re-use the regular invocation push
        // with "/connect" as the body; the dispatcher's bare-/connect
        // path opens the picker.
        //
        // The Flow B Telegram fixture deletes any prior room binding
        // (so the bare-/connect handler is exercised); the matrix test
        // is responsible for not calling this after a binding exists.
        self.push_invocation_event(addr, ctx, "/connect").await
    }

    async fn push_picker_selection(
        &self,
        addr: SocketAddr,
        ctx: &ChatMatrixContext,
        index: usize,
    ) -> anyhow::Result<()> {
        // Telegram's picker accepts either "N" or "/connect N".  Use
        // the slash form so it routes through the canonical /connect
        // handler (mirrors the chat_rooms.rs Slice 2 test).
        let body = format!("/connect {index}");
        self.push_invocation_event(addr, ctx, &body).await
    }

    async fn outbound_count(&self, ctx: &ChatMatrixContext) -> usize {
        if let Ok(mock) = ctx.mock_client.clone().downcast::<MockTelegramApiClient>() {
            mock.outbox().len()
        } else {
            0
        }
    }

    async fn read_outbound_bodies(&self, ctx: &ChatMatrixContext) -> Vec<String> {
        if let Ok(mock) = ctx.mock_client.clone().downcast::<MockTelegramApiClient>() {
            mock.outbox().iter().map(|m| m.text.clone()).collect()
        } else {
            Vec::new()
        }
    }
}
