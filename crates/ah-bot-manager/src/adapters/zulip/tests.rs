// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Adapter-level unit tests for Zulip-Channel M1.
//!
//! Two tests (matching the spec's verification entries):
//!
//! - `zulip_message_envelope_parse` — parses a representative Generic
//!   webhook payload into [`ParsedZulipEvent`] with the right
//!   `stream_id`, `topic`, `sender_id`, `content`, and `message_id`.
//! - `zulip_markdown_render_with_mentions` — produces valid
//!   Zulip-flavor Markdown for the `@**user**` mention, spoiler, and
//!   code-block helpers.

use super::client::{
    MockZulipApiClient, RealZulipApiClient, ZULIP_CHANNEL_TYPE, ZulipApiClient, ZulipStream,
    ZulipUser,
};
use super::events::{ParsedZulipChatKind, parse_inbound};
use super::topic::{render_code_block, render_mention, render_spoiler_block};
use crate::conversational_channel::{
    BodyFormat, ContextRef, ConversationUnit, ConversationalChannel, InstallationAuthModel,
    MentionResolution, OrgInstall, WebhookSignatureScheme,
};
use std::collections::HashMap;

fn sample_install() -> OrgInstall {
    let mut extra = HashMap::new();
    extra.insert(
        "platform_base_url".to_string(),
        serde_json::Value::String("https://acme.zulipchat.com".to_string()),
    );
    extra.insert(
        "bot_email".to_string(),
        serde_json::Value::String("agent-harbor-bot@acme.zulipchat.com".to_string()),
    );
    extra.insert(
        "bot_api_key".to_string(),
        serde_json::Value::String("DUMMY_API_KEY_40CHAR".to_string()),
    );
    extra.insert(
        "bot_full_name".to_string(),
        serde_json::Value::String("Agent Harbor".to_string()),
    );
    OrgInstall {
        id: "install-1".to_string(),
        channel_type: ZULIP_CHANNEL_TYPE.to_string(),
        bot_handle: "Agent Harbor".to_string(),
        tenant_id: "11111111-1111-1111-1111-111111111111".to_string(),
        extra,
    }
}

#[test]
fn zulip_message_envelope_parse() {
    // Stream message envelope — the dominant inbound shape.
    let envelope = serde_json::json!({
        "bot_email": "agent-harbor-bot@acme.zulipchat.com",
        "trigger": "mention",
        "message": {
            "id": 12345,
            "sender_id": 42,
            "sender_email": "alice@acme.zulipchat.com",
            "sender_full_name": "Alice Adams",
            "stream_id": 7,
            "display_recipient": "general",
            "subject": "design discussion",
            "content": "@**Agent Harbor** can you review the latest commit?",
            "type": "stream",
            "timestamp": 1700000000,
        }
    });
    let parsed = parse_inbound(&envelope).expect("stream envelope parses");
    assert_eq!(parsed.message_id, 12345);
    assert_eq!(parsed.sender_id, 42);
    assert_eq!(parsed.sender_full_name, "Alice Adams");
    assert_eq!(parsed.sender_email, "alice@acme.zulipchat.com");
    assert_eq!(parsed.stream_id, Some(7));
    assert_eq!(parsed.stream_name, "general");
    assert_eq!(parsed.topic, "design discussion");
    assert_eq!(parsed.chat_kind, ParsedZulipChatKind::Stream);
    assert_eq!(
        parsed.content,
        "@**Agent Harbor** can you review the latest commit?"
    );
    assert_eq!(parsed.timestamp, 1700000000);
    assert!(parsed.dm_user_ids.is_empty());
    assert_eq!(parsed.channel_type, ZULIP_CHANNEL_TYPE);

    // DM envelope — `display_recipient` is an array, no topic.
    let dm_envelope = serde_json::json!({
        "bot_email": "agent-harbor-bot@acme.zulipchat.com",
        "trigger": "private_message",
        "message": {
            "id": 999,
            "sender_id": 42,
            "sender_email": "alice@acme.zulipchat.com",
            "sender_full_name": "Alice Adams",
            "display_recipient": [
                {"id": 42, "email": "alice@acme.zulipchat.com", "full_name": "Alice Adams"},
                {"id": 99, "email": "bot@acme.zulipchat.com",   "full_name": "Agent Harbor"}
            ],
            "subject": "",
            "content": "hi bot",
            "type": "private",
            "timestamp": 1700000100,
        }
    });
    let parsed_dm = parse_inbound(&dm_envelope).expect("dm envelope parses");
    assert_eq!(parsed_dm.message_id, 999);
    assert_eq!(parsed_dm.chat_kind, ParsedZulipChatKind::Private);
    assert_eq!(parsed_dm.stream_id, None);
    assert_eq!(parsed_dm.topic, "");
    assert_eq!(parsed_dm.dm_user_ids, vec![42, 99]);
    assert_eq!(parsed_dm.content, "hi bot");

    // Malformed envelope (no `message` key) — must return None.
    let malformed = serde_json::json!({"bot_email": "x"});
    assert!(parse_inbound(&malformed).is_none());

    // Unknown type — must return None.
    let weird = serde_json::json!({
        "message": {"id": 1, "type": "robot"}
    });
    assert!(parse_inbound(&weird).is_none());
}

#[test]
fn zulip_markdown_render_with_mentions() {
    // Mention.
    let m = render_mention("Alice Adams");
    assert_eq!(m, "@**Alice Adams**");

    // Bot mention (the M1 case the dispatcher cares about).
    let bot = render_mention("Agent Harbor");
    assert_eq!(bot, "@**Agent Harbor**");

    // Spoiler with a title.
    let sp = render_spoiler_block("answer", "42");
    assert!(sp.starts_with("```spoiler answer\n"));
    assert!(sp.contains("42"));
    assert!(sp.trim_end().ends_with("```"));

    // Spoiler without a title (title-line omitted).
    let sp_no_title = render_spoiler_block("", "hidden");
    assert!(sp_no_title.starts_with("```spoiler\n"));
    assert!(!sp_no_title.starts_with("```spoiler \n"));
    assert!(sp_no_title.contains("hidden"));

    // Code block with a language tag.
    let code = render_code_block("rust", "let x = 1;");
    assert!(code.starts_with("```rust\n"));
    assert!(code.contains("let x = 1;"));
    assert!(code.trim_end().ends_with("```"));

    // Code block without language.
    let code_plain = render_code_block("", "echo hi");
    assert!(code_plain.starts_with("```\n"));
    assert!(code_plain.contains("echo hi"));

    // Compose: an agent's canonical reply with a mention + a code
    // snippet illustrates the typical outbound shape.
    let reply = format!(
        "{} thanks for the report — here's the patch:\n\n{}",
        render_mention("Alice Adams"),
        render_code_block("diff", "-old\n+new"),
    );
    assert!(reply.starts_with("@**Alice Adams** "));
    assert!(reply.contains("```diff\n"));
    assert!(reply.contains("+new"));
}

#[test]
fn zulip_conversation_unit_for_context_aware() {
    // The first multi-network test of `conversation_unit_for`.
    let client = RealZulipApiClient::new();
    // No context → SlidingWindow.
    assert_eq!(client.conversation_unit_for(None), ConversationUnit::SlidingWindow);
    // DM context → SlidingWindow.
    let dm_ctx = ContextRef {
        stream_id: None,
        topic: None,
        dm_users: Some(vec![1, 2]),
    };
    assert_eq!(
        client.conversation_unit_for(Some(&dm_ctx)),
        ConversationUnit::SlidingWindow
    );
    // Stream + topic → BoundedThread.
    let topic_ctx = ContextRef {
        stream_id: Some(7),
        topic: Some("design discussion".to_string()),
        dm_users: None,
    };
    assert_eq!(
        client.conversation_unit_for(Some(&topic_ctx)),
        ConversationUnit::BoundedThread
    );
    // Stream + empty topic string → SlidingWindow (defensive: an
    // empty `subject` is treated as "no topic").
    let empty_topic_ctx = ContextRef {
        stream_id: Some(7),
        topic: Some(String::new()),
        dm_users: None,
    };
    assert_eq!(
        client.conversation_unit_for(Some(&empty_topic_ctx)),
        ConversationUnit::SlidingWindow
    );

    // The default (no-context) `conversation_unit` is SlidingWindow.
    assert_eq!(client.conversation_unit(), ConversationUnit::SlidingWindow);

    // Body format + auth model + webhook scheme.
    assert_eq!(client.body_format(), BodyFormat::Markdown);
    assert_eq!(client.auth_model(), InstallationAuthModel::ApiKey);
    assert_eq!(
        client.webhook_signature_scheme(),
        WebhookSignatureScheme::NoWebhook
    );
    match client.mention_resolution() {
        MentionResolution::StringMatch { bot_handle } => {
            assert!(bot_handle.is_empty(), "default bot_handle is empty");
        }
        other => panic!("expected StringMatch, got {other:?}"),
    }
    assert_eq!(client.channel_type(), ZULIP_CHANNEL_TYPE);
}

#[tokio::test]
async fn zulip_mock_client_records_stream_and_dm_outbox() {
    let client = MockZulipApiClient::new();
    let install = sample_install();

    // Stream send.
    let id = client
        .send_message_stream(&install, "general", "design discussion", "hello topic")
        .await
        .expect("stream send");
    assert!(id > 0);

    let outbox = client.stream_outbox();
    assert_eq!(outbox.len(), 1);
    assert_eq!(outbox[0].stream, "general");
    assert_eq!(outbox[0].topic, "design discussion");
    assert_eq!(outbox[0].content, "hello topic");
    assert_eq!(outbox[0].install_id, "install-1");

    // DM send.
    let dm_id = client
        .send_message_dm(&install, &[42, 99], "hello dm")
        .await
        .expect("dm send");
    assert!(dm_id > id);
    let dm_outbox = client.dm_outbox();
    assert_eq!(dm_outbox.len(), 1);
    assert_eq!(dm_outbox[0].to_user_ids, vec![42, 99]);

    // Scripted reads.
    client.set_user(ZulipUser {
        user_id: 42,
        full_name: "Alice".to_string(),
        email: "alice@acme.zulipchat.com".to_string(),
        is_bot: false,
    });
    let u = client.get_user(&install, 42).await.expect("user lookup");
    assert_eq!(u.full_name, "Alice");

    client.set_streams(vec![ZulipStream {
        stream_id: 7,
        name: "general".to_string(),
        description: String::new(),
    }]);
    let streams = client.get_streams(&install).await.expect("streams");
    assert_eq!(streams.len(), 1);
    assert_eq!(streams[0].name, "general");
}
