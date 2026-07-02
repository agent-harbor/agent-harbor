// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Manager-Decision-Making **M5** — channel-prompt wiring & Personal-Assistant
//! role, end-to-end through the real inbound-channel dispatcher.
//!
//! These tests drive the production [`ChannelInboundDispatcher`] with a real
//! [`ManagerChannelHandler`], mocking ONLY the two allowed boundaries per
//! `docs/contributors/Designing-Automated-Tests.md`:
//!
//! - the **chat platform** — a [`FakeChannel`] that publishes scripted inbound
//!   messages and captures every routed outbound reply (the per-platform test
//!   double), and
//! - the **LLM** — a [`ScriptedManagerLlm`] whose recorded prompts are asserted
//!   on to prove the correct template + injected variables reached the model.
//!
//! Everything in between — the dispatcher's classification, prompt selection,
//! parametric variable injection, the Personal-Assistant disambiguation +
//! dispatch — is the real code under test.
//!
//! Verification entries:
//!   * `e2e_channel_message_routed_to_parametric_prompt`
//!   * `e2e_personal_assistant_dm_disambiguates_workspace`

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use ah_core::channel_registry::{ChannelRegistration, ChannelRegistry};
use ah_core::communication::{
    ChannelCapabilities, ChannelError, ChannelMessage, ChannelRouter, ChannelStatus, ChatKind,
    CommunicationChannel, ConversationContext, InboundMessage, MessageId,
};
use ah_lib_loader::AhLib;
use ah_local_db::{Database, TenantContext, TenantId};
use ah_manager_agent::decision::{
    ChannelDecisionFramework, ChannelSharedContext, DmWorkspacePinStore,
    InMemoryDmWorkspacePinStore, InMemoryWorkspaceDirectory, ManagerSituation,
    PersonalAssistantRole, PromptAssembler, ReachableWorkspace, RecordingSubPromptDispatcher,
    ScriptedManagerLlm,
};
use ah_rest_server::channel_inbound::ChannelInboundDispatcher;
use ah_rest_server::manager_channel_handler::ManagerChannelHandler;
use tokio::sync::mpsc;

// ---------------------------------------------------------------------------
// Chat-platform double (the only mocked boundary besides the LLM)
// ---------------------------------------------------------------------------

/// A `CommunicationChannel` that publishes scripted inbound messages and
/// records every outbound `ChannelMessage` the dispatcher routes back — the
/// per-platform test double, standing in for Telegram/Slack/GitHub/email.
struct FakeChannel {
    channel_type: String,
    rx: Mutex<Option<mpsc::Receiver<InboundMessage>>>,
    sent: Arc<Mutex<Vec<ChannelMessage>>>,
}

impl FakeChannel {
    fn new(channel_type: &str) -> Arc<Self> {
        let (_tx, rx) = mpsc::channel(16);
        Arc::new(Self {
            channel_type: channel_type.to_string(),
            rx: Mutex::new(Some(rx)),
            sent: Arc::new(Mutex::new(Vec::new())),
        })
    }

    fn sent_messages(&self) -> Vec<ChannelMessage> {
        self.sent.lock().unwrap().clone()
    }
}

impl CommunicationChannel for FakeChannel {
    fn channel_type(&self) -> &str {
        &self.channel_type
    }
    fn capabilities(&self) -> ChannelCapabilities {
        ChannelCapabilities::default()
    }
    fn status(&self) -> ChannelStatus {
        ChannelStatus::Connected
    }
    fn send(&self, message: &ChannelMessage) -> Result<MessageId, ChannelError> {
        self.sent.lock().unwrap().push(message.clone());
        Ok(message.id.clone())
    }
    fn subscribe(&self) -> Option<mpsc::Receiver<InboundMessage>> {
        self.rx.lock().unwrap().take()
    }
}

/// Wrapper so `ChannelRouter::new` can own the channel while the test keeps a
/// handle for asserting on captured outbound.
struct FakeChannelDelegate(Arc<FakeChannel>);

impl CommunicationChannel for FakeChannelDelegate {
    fn channel_type(&self) -> &str {
        self.0.channel_type()
    }
    fn capabilities(&self) -> ChannelCapabilities {
        self.0.capabilities()
    }
    fn status(&self) -> ChannelStatus {
        self.0.status()
    }
    fn send(&self, message: &ChannelMessage) -> Result<MessageId, ChannelError> {
        self.0.send(message)
    }
    fn subscribe(&self) -> Option<mpsc::Receiver<InboundMessage>> {
        self.0.subscribe()
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn tenant() -> TenantContext {
    TenantContext::new(TenantId::new("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa").unwrap())
}

fn registration(channel_type: &str, chat_id: &str, workspace: &str) -> ChannelRegistration {
    let mut config = HashMap::new();
    config.insert("chat_id".to_string(), chat_id.to_string());
    config.insert("workspace".to_string(), workspace.to_string());
    ChannelRegistration {
        channel_type: channel_type.to_string(),
        config,
        registered_at: chrono::Utc::now().to_rfc3339(),
    }
}

fn inbound(
    channel_type: &str,
    chat_id: &str,
    thread_id: &str,
    text: &str,
    chat_kind: Option<ChatKind>,
) -> InboundMessage {
    InboundMessage {
        content: text.to_string(),
        sender: "alice".to_string(),
        platform_user_id: Some("u-1".to_string()),
        channel_type: channel_type.to_string(),
        conversation: Some(ConversationContext {
            conversation_id: chat_id.to_string(),
            thread_id: Some(thread_id.to_string()),
            channel_type: channel_type.to_string(),
            reply_to: None,
            chat_kind,
        }),
        timestamp: chrono::Utc::now().timestamp() as u64,
        mentions: Vec::new(),
        reply_to: None,
    }
}

/// Build a dispatcher wired to `handler` and the `FakeChannel`.
async fn dispatcher_for(
    channel_type: &str,
    chat_id: &str,
    workspace: &str,
    handler: Arc<dyn ah_rest_server::channel_inbound::MessageHandler>,
) -> (Arc<Database>, Arc<FakeChannel>, ChannelInboundDispatcher) {
    let db = Arc::new(Database::open_in_memory().await.unwrap());
    let fake = FakeChannel::new(channel_type);
    let router = Arc::new(ChannelRouter::new(vec![Box::new(FakeChannelDelegate(
        fake.clone(),
    ))]));
    let mut registry = ChannelRegistry::default();
    registry.channels.insert(
        channel_type.to_string(),
        registration(channel_type, chat_id, workspace),
    );
    let dispatcher = ChannelInboundDispatcher::new(db.clone(), router, registry, tenant(), handler);
    (db, fake, dispatcher)
}

// ---------------------------------------------------------------------------
// e2e_channel_message_routed_to_parametric_prompt
// ---------------------------------------------------------------------------

/// One column of the chat matrix: a network + its expected conversation unit.
struct MatrixColumn {
    channel_type: &'static str,
    /// The `{{CONVERSATION_UNIT}}` the parametric template must carry for this
    /// network (chat-style = SlidingWindow, thread-style = BoundedThread).
    expected_unit: &'static str,
    /// The outbound affordance tag the injected prompt must carry.
    expected_affordance: &'static str,
    /// Whether messages on this network are addressed to a group/room
    /// (SlidingWindow) or a thread (BoundedThread) — used only to pick a chat
    /// kind for the synthetic inbound.
    thread_style: bool,
}

/// A workspace-pinned inbound message on each network is handled via the ONE
/// parametric `Channel-Message` template, with the correct injected variables —
/// across the chat matrix (chat-style + thread-style + email).
#[tokio::test(flavor = "multi_thread")]
async fn e2e_channel_message_routed_to_parametric_prompt() {
    let _ = tracing_subscriber::fmt::try_init();

    let matrix = [
        MatrixColumn {
            channel_type: "telegram",
            expected_unit: "SlidingWindow",
            expected_affordance: "reply-in-room",
            thread_style: false,
        },
        MatrixColumn {
            channel_type: "slack",
            expected_unit: "SlidingWindow",
            expected_affordance: "reply-in-room",
            thread_style: false,
        },
        MatrixColumn {
            channel_type: "github",
            expected_unit: "BoundedThread",
            expected_affordance: "post-comment-on-thread",
            thread_style: true,
        },
        MatrixColumn {
            channel_type: "email",
            expected_unit: "BoundedThread",
            expected_affordance: "email-reply",
            thread_style: true,
        },
    ];

    for col in matrix {
        let workspace = "acme/web";
        // The LLM is the only mocked reasoning boundary; it is keyed to the
        // parametric ChannelMessage situation, proving the router picked that
        // template (a per-platform fork would key a different situation).
        let llm = Arc::new(ScriptedManagerLlm::new().with(
            ManagerSituation::ChannelMessage,
            r#"On it. {"action":"continue","message":"Parser work is 60% complete; continuing."}"#,
        ));
        let framework =
            ChannelDecisionFramework::new(PromptAssembler::new(AhLib::embedded()), llm.clone());
        let handler = Arc::new(ManagerChannelHandler::new(
            framework,
            ChannelSharedContext::with_spec_root("/repo/specs/Public"),
        ));

        let chat_id = "room-1";
        let (_db, fake, dispatcher) =
            dispatcher_for(col.channel_type, chat_id, workspace, handler).await;

        let chat_kind = if col.thread_style {
            None // thread-style networks don't surface a chat-kind; treated as pinned
        } else {
            Some(ChatKind::Group)
        };
        dispatcher
            .handle_one(inbound(
                col.channel_type,
                chat_id,
                "msg-1",
                "@bot what's the status of the parser work?",
                chat_kind,
            ))
            .await
            .expect("handle_one");

        // ---- Assert: the parametric template + injected variables. ----
        let recorded = llm.recorded_prompts();
        assert_eq!(
            recorded.len(),
            1,
            "[{}] the Manager LLM was invoked exactly once",
            col.channel_type
        );
        let (situation, prompt) = &recorded[0];
        assert_eq!(
            *situation,
            ManagerSituation::ChannelMessage,
            "[{}] workspace-pinned message must use the parametric Channel-Message template",
            col.channel_type
        );
        // The parametric variables are injected from the dispatcher's existing
        // classification (deliverable 2).
        assert!(
            prompt.contains(col.expected_unit),
            "[{}] prompt must carry conversation unit {} — got:\n{prompt}",
            col.channel_type,
            col.expected_unit
        );
        assert!(
            prompt.contains(col.expected_affordance),
            "[{}] prompt must carry outbound affordance {}",
            col.channel_type,
            col.expected_affordance
        );
        assert!(
            prompt.contains(workspace),
            "[{}] prompt must carry the pinned workspace",
            col.channel_type
        );
        assert!(
            prompt.contains("status of the parser work"),
            "[{}] prompt must carry the inbound message",
            col.channel_type
        );
        assert!(
            prompt.contains("operator"),
            "[{}] prompt must carry the resolved RBAC authorization scope",
            col.channel_type
        );
        assert!(
            prompt.contains("/repo/specs/Public"),
            "[{}] prompt must carry the spec root",
            col.channel_type
        );
        // No per-platform prompt fork: the tone/affordance hint is the platform
        // name, but the template is the shared parametric one.
        assert!(
            prompt.contains(col.channel_type),
            "[{}] prompt carries the platform hint",
            col.channel_type
        );

        // ---- Assert: the Manager's reply round-tripped to the platform. ----
        let sent = fake.sent_messages();
        assert_eq!(
            sent.len(),
            1,
            "[{}] exactly one outbound reply routed to the platform",
            col.channel_type
        );
        assert!(
            sent[0].content.contains("Parser work is 60% complete"),
            "[{}] the Manager's chosen message is delivered on-channel",
            col.channel_type
        );
    }
}

// ---------------------------------------------------------------------------
// e2e_personal_assistant_dm_disambiguates_workspace
// ---------------------------------------------------------------------------

/// A private DM with no pinned workspace and MULTIPLE reachable workspaces
/// drives the Personal-Assistant role to disambiguate (ask which workspace);
/// after the user selects one it is pinned and the assistant acts in it.
#[tokio::test(flavor = "multi_thread")]
async fn e2e_personal_assistant_dm_disambiguates_workspace() {
    let _ = tracing_subscriber::fmt::try_init();

    // The user reaches two workspaces → disambiguation is required.
    let directory = Arc::new(InMemoryWorkspaceDirectory::new().with_user(
        "u-1",
        vec![
            ReachableWorkspace {
                tenant_id: "t-1".to_string(),
                workspace_id: "acme/web".to_string(),
                display_name: "acme/web".to_string(),
                recent_activity: Some("active 5m ago".to_string()),
            },
            ReachableWorkspace {
                tenant_id: "t-1".to_string(),
                workspace_id: "acme/infra".to_string(),
                display_name: "acme/infra".to_string(),
                recent_activity: None,
            },
        ],
    ));
    let pins = Arc::new(InMemoryDmWorkspacePinStore::new());
    let dispatch = Arc::new(RecordingSubPromptDispatcher::new());
    let role = Arc::new(PersonalAssistantRole::new(
        directory,
        pins.clone(),
        dispatch.clone(),
    ));

    // ---- Turn 1: DM with no pin → the assistant must ask which workspace. ----
    let llm = Arc::new(
        ScriptedManagerLlm::new().with(
            ManagerSituation::PersonalAssistantMessage,
            r#"You can reach several workspaces. {"action":"continue","message":"Which workspace should I run the tests in — acme/web or acme/infra?"}"#,
        ),
    );
    let framework =
        ChannelDecisionFramework::new(PromptAssembler::new(AhLib::embedded()), llm.clone());
    let handler = Arc::new(
        ManagerChannelHandler::new(framework, {
            let mut shared = ChannelSharedContext::with_spec_root("/repo/specs/Public");
            shared.available_cli_tools = vec![
                "list-workspaces".to_string(),
                "dispatch-sub-prompt".to_string(),
            ];
            shared
        })
        .with_personal_assistant(role.clone()),
    );

    // The DM shares the dispatcher's session across turns (same conversation +
    // idle window), so the pin set in turn 2 survives to turn 3.
    let (_db, fake, dispatcher) = dispatcher_for("telegram", "dm-99", "unused", handler).await;

    dispatcher
        .handle_one(inbound(
            "telegram",
            "dm-99",
            "m-1",
            "please run the test suite",
            Some(ChatKind::Private),
        ))
        .await
        .expect("turn 1");

    // The personal-assistant template was selected and the reachable set was
    // injected so the Manager could ask.
    let recorded = llm.recorded_prompts();
    assert_eq!(recorded.len(), 1, "one LLM call on turn 1");
    let (situation, prompt) = &recorded[0];
    assert_eq!(
        *situation,
        ManagerSituation::PersonalAssistantMessage,
        "a private DM must use the Personal-Assistant template (distinct handler)"
    );
    assert!(prompt.contains("acme/web"), "reachable workspaces injected");
    assert!(
        prompt.contains("acme/infra"),
        "reachable workspaces injected"
    );
    assert!(
        prompt.contains("list-workspaces") && prompt.contains("dispatch-sub-prompt"),
        "the personal-assistant tools are injected"
    );
    // No pin yet, and nothing dispatched — the assistant is still asking.
    assert!(
        pins.get_pin("dm-99").await.unwrap().is_none(),
        "no workspace pinned before the user disambiguates"
    );
    assert!(
        dispatch.calls().is_empty(),
        "the assistant does not act before disambiguation"
    );
    // The disambiguation question round-tripped to the platform.
    let sent = fake.sent_messages();
    assert_eq!(sent.len(), 1);
    assert!(
        sent[0].content.contains("Which workspace"),
        "the assistant asked which workspace"
    );

    // ---- Turn 2: the user answers "acme/infra"; pin it via the role. ----
    // The dispatcher mints one session id per conversation within the idle
    // window and keys the DM pin by that id; recover it from the persisted
    // channel-message rows so the pin lands under the same DM session the
    // handler reads on the follow-up turn.
    let session_id = {
        use ah_local_db::{ChannelMessageFilter, ChannelMessageStore};
        let tenant_ctx = tenant();
        let store = ChannelMessageStore::new(_db.pool(), &tenant_ctx);
        let rows = store.list(&ChannelMessageFilter::default()).await.unwrap();
        rows.iter()
            .find_map(|r| r.session_id.clone())
            .expect("a session id was assigned to the DM")
    };
    role.select_workspace(&session_id, "u-1", "t-1", "acme/infra")
        .await
        .expect("pin under the DM session id");

    // ---- Turn 3: a follow-up DM resolves to the pinned workspace and acts. ----
    let llm2 = Arc::new(ScriptedManagerLlm::new().with(
        ManagerSituation::PersonalAssistantMessage,
        r#"{"action":"continue","message":"Running the test suite in acme/infra now."}"#,
    ));
    let framework2 =
        ChannelDecisionFramework::new(PromptAssembler::new(AhLib::embedded()), llm2.clone());
    let handler2 = Arc::new(
        ManagerChannelHandler::new(
            framework2,
            ChannelSharedContext::with_spec_root("/repo/specs/Public"),
        )
        .with_personal_assistant(role.clone()),
    );
    // Reuse the same db + router so the session id / pin line up.
    let router2 = Arc::new(ChannelRouter::new(vec![Box::new(FakeChannelDelegate(
        fake.clone(),
    ))]));
    let mut registry2 = ChannelRegistry::default();
    registry2.channels.insert(
        "telegram".to_string(),
        registration("telegram", "dm-99", "unused"),
    );
    let dispatcher2 =
        ChannelInboundDispatcher::new(_db.clone(), router2, registry2, tenant(), handler2);

    dispatcher2
        .handle_one(inbound(
            "telegram",
            "dm-99",
            "m-2",
            "go ahead",
            Some(ChatKind::Private),
        ))
        .await
        .expect("turn 3");

    // The Manager acted in the pinned workspace via dispatch-sub-prompt.
    let calls = dispatch.calls();
    assert_eq!(
        calls.len(),
        1,
        "the assistant dispatched exactly one sub-prompt after disambiguation"
    );
    assert_eq!(
        calls[0].0.workspace_id, "acme/infra",
        "the assistant acted in the workspace the user selected"
    );
    // The prompt on turn 3 shows the pin (no re-ask).
    let recorded2 = llm2.recorded_prompts();
    assert_eq!(recorded2.len(), 1);
    assert!(
        recorded2[0].1.contains("acme/infra"),
        "the pinned workspace is injected on the follow-up turn"
    );
}
