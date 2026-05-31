// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the channel message store (Telegram/Slack/email
//! chat history persistence).
//!
//! Exercises: round-trip insert/list, tenant isolation, since-timestamp
//! filtering, latest-for lookup, and session-scoped queries.

use ah_local_db::{
    ChannelMessageDirection, ChannelMessageFilter, ChannelMessageRecord, ChannelMessageStore,
    Database, TenantContext, TenantId,
};

fn record(
    channel_type: &str,
    conversation_id: &str,
    timestamp: i64,
    direction: ChannelMessageDirection,
    sender: &str,
    content: &str,
    session_id: Option<&str>,
) -> ChannelMessageRecord {
    ChannelMessageRecord {
        id: 0,
        channel_type: channel_type.to_string(),
        conversation_id: conversation_id.to_string(),
        external_message_id: None,
        timestamp,
        direction,
        sender: sender.to_string(),
        content: content.to_string(),
        session_id: session_id.map(str::to_string),
        created_at: String::new(),
    }
}

#[tokio::test]
async fn insert_and_list_round_trip() {
    let db = Database::open_in_memory().await.unwrap();
    let tenant = TenantContext::new(TenantId::new("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa").unwrap());
    let store = ChannelMessageStore::new(db.pool(), &tenant);

    let id = store
        .insert(&record(
            "telegram",
            "42",
            1700000000,
            ChannelMessageDirection::Inbound,
            "alice",
            "Hello agent",
            None,
        ))
        .await
        .unwrap();
    assert!(id > 0);

    let listed = store.list(&ChannelMessageFilter::default()).await.unwrap();
    assert_eq!(listed.len(), 1);
    let row = &listed[0];
    assert_eq!(row.id, id);
    assert_eq!(row.channel_type, "telegram");
    assert_eq!(row.conversation_id, "42");
    assert_eq!(row.timestamp, 1700000000);
    assert_eq!(row.direction, ChannelMessageDirection::Inbound);
    assert_eq!(row.sender, "alice");
    assert_eq!(row.content, "Hello agent");
    assert!(row.session_id.is_none());
    assert!(!row.created_at.is_empty());
}

#[tokio::test]
async fn tenant_isolation_blocks_cross_tenant_reads() {
    let db = Database::open_in_memory().await.unwrap();
    let tenant_a =
        TenantContext::new(TenantId::new("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa").unwrap());
    let tenant_b =
        TenantContext::new(TenantId::new("bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb").unwrap());

    ChannelMessageStore::new(db.pool(), &tenant_a)
        .insert(&record(
            "telegram",
            "42",
            1700000000,
            ChannelMessageDirection::Inbound,
            "alice",
            "tenant-A message",
            None,
        ))
        .await
        .unwrap();

    let store_b = ChannelMessageStore::new(db.pool(), &tenant_b);
    let visible_to_b = store_b.list(&ChannelMessageFilter::default()).await.unwrap();
    assert!(
        visible_to_b.is_empty(),
        "tenant B must not see tenant A's messages"
    );
    let latest_for_b = store_b.latest_for("telegram", "42").await.unwrap();
    assert!(latest_for_b.is_none());
}

#[tokio::test]
async fn list_filters_by_channel_conversation_and_since() {
    let db = Database::open_in_memory().await.unwrap();
    let tenant = TenantContext::new(TenantId::new("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa").unwrap());
    let store = ChannelMessageStore::new(db.pool(), &tenant);

    for (chan, conv, ts, content) in [
        ("telegram", "42", 1700000000, "old-tg-42"),
        ("telegram", "42", 1700000100, "new-tg-42"),
        ("telegram", "99", 1700000050, "tg-99"),
        ("slack", "C1", 1700000050, "slack-C1"),
    ] {
        store
            .insert(&record(
                chan,
                conv,
                ts,
                ChannelMessageDirection::Inbound,
                "alice",
                content,
                None,
            ))
            .await
            .unwrap();
    }

    let tg_42 = store
        .list(&ChannelMessageFilter {
            channel_type: Some("telegram".to_string()),
            conversation_id: Some("42".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(tg_42.len(), 2);
    assert_eq!(tg_42[0].content, "old-tg-42");
    assert_eq!(tg_42[1].content, "new-tg-42");

    let recent = store
        .list(&ChannelMessageFilter {
            channel_type: Some("telegram".to_string()),
            conversation_id: Some("42".to_string()),
            since_timestamp: Some(1700000050),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(recent.len(), 1);
    assert_eq!(recent[0].content, "new-tg-42");

    let slack_only = store
        .list(&ChannelMessageFilter {
            channel_type: Some("slack".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(slack_only.len(), 1);
    assert_eq!(slack_only[0].content, "slack-C1");
}

#[tokio::test]
async fn latest_for_returns_most_recent_or_none() {
    let db = Database::open_in_memory().await.unwrap();
    let tenant = TenantContext::new(TenantId::new("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa").unwrap());
    let store = ChannelMessageStore::new(db.pool(), &tenant);

    assert!(store.latest_for("telegram", "42").await.unwrap().is_none());

    for (ts, content) in [
        (1700000000, "first"),
        (1700000200, "last"),
        (1700000100, "middle"),
    ] {
        store
            .insert(&record(
                "telegram",
                "42",
                ts,
                ChannelMessageDirection::Inbound,
                "alice",
                content,
                None,
            ))
            .await
            .unwrap();
    }

    let latest = store.latest_for("telegram", "42").await.unwrap().unwrap();
    assert_eq!(latest.content, "last");
    assert_eq!(latest.timestamp, 1700000200);
}

#[tokio::test]
async fn session_id_filter_scopes_to_one_session() {
    let db = Database::open_in_memory().await.unwrap();
    let tenant = TenantContext::new(TenantId::new("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa").unwrap());
    let store = ChannelMessageStore::new(db.pool(), &tenant);

    for (ts, sid, content) in [
        (1700000000, Some("session-1"), "s1-msg"),
        (1700000100, Some("session-2"), "s2-msg"),
        (1700000050, None, "no-session"),
    ] {
        store
            .insert(&record(
                "telegram",
                "42",
                ts,
                ChannelMessageDirection::Inbound,
                "alice",
                content,
                sid,
            ))
            .await
            .unwrap();
    }

    let s1 = store
        .list(&ChannelMessageFilter {
            session_id: Some("session-1".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(s1.len(), 1);
    assert_eq!(s1[0].content, "s1-msg");
}

#[tokio::test]
async fn direction_round_trips_outbound() {
    let db = Database::open_in_memory().await.unwrap();
    let tenant = TenantContext::new(TenantId::new("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa").unwrap());
    let store = ChannelMessageStore::new(db.pool(), &tenant);

    store
        .insert(&record(
            "telegram",
            "42",
            1700000000,
            ChannelMessageDirection::Outbound,
            "agent",
            "agent reply",
            Some("session-1"),
        ))
        .await
        .unwrap();

    let rows = store.list(&ChannelMessageFilter::default()).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].direction, ChannelMessageDirection::Outbound);
    assert_eq!(rows[0].sender, "agent");
}
