// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS9: the Slack history adapter, end to end into the real history store.
//!
//! Mock justification: there is no Slack workspace a test may use (no live
//! account, and no test may reach the network). The adapter's logic (paging,
//! cursors, threading, names, Markdown, attachments) runs against
//! `MockSlackApi`, the deterministic recording double the adapter contract
//! asks for (`specs/External-Conversation-Routing.md` § "Adapter Mock impl
//! contract"). The real HTTP client (`RealSlackApi`) runs against a loopback
//! `wiremock` server that answers as Slack's Web API documents
//! (<https://api.slack.com/web>): the `ok`/`error` envelope, cursor
//! pagination, `429` with `Retry-After`. Everything else is real: the
//! history store on a real SQLite file, its encryption, its search. Every
//! workspace, user, message and token is an invented fixture.

mod support;

use std::sync::Arc;
use std::time::Duration;

use ah_domain_types::conversation::{HistoryAuthorRole, MESSAGES_SOURCE};
use ah_history_adapters::doubles::slack::{MockSlackApi, SlackCall, SlackCallKind};
use ah_history_adapters::slack::{
    RealSlackApi, SlackAdapter, SlackApi as _, SlackChannel, SlackFile, SlackMessage, SlackProfile,
    SlackReaction, SlackUser,
};
use ah_history_adapters::{AdapterError, RecordingSleeper, Secret};
use ah_local_db::history::{HistoryAdapter as _, HistoryError, HistoryStore as _, sync_adapter};
use support::{StoreFixture, every_source, find, partition, transcripts};
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// 2026-10-20T08:00:00Z.
const DAY: i64 = 1_792_483_200;

fn ts(offset: i64) -> String {
    format!("{}.000100", DAY + offset)
}

fn message(offset: i64, user: &str, text: &str) -> SlackMessage {
    SlackMessage {
        ts: ts(offset),
        user: Some(user.to_string()),
        text: text.to_string(),
        ..SlackMessage::default()
    }
}

fn user(id: &str, display: &str) -> SlackUser {
    SlackUser {
        id: id.to_string(),
        name: Some(display.to_lowercase().replace(' ', ".")),
        profile: SlackProfile {
            display_name: Some(display.to_string()),
            real_name: None,
        },
        ..SlackUser::default()
    }
}

fn channel(id: &str, name: &str) -> SlackChannel {
    SlackChannel {
        id: id.to_string(),
        name: Some(name.to_string()),
        ..SlackChannel::default()
    }
}

/// A workspace with a threaded channel, a direct message and a second page
/// of channels.
fn workspace() -> MockSlackApi {
    let mut root = message(0, "U0BEA", "*Deploy* plan for <#C0GEN> with <@U0ADA>");
    root.thread_ts = Some(ts(0));
    root.reply_count = Some(2);
    root.reactions = vec![SlackReaction {
        name: "eyes".to_string(),
        count: 2,
    }];
    root.files = vec![SlackFile {
        id: "F0NOTES".to_string(),
        name: Some("rollout.txt".to_string()),
        mimetype: Some("text/plain".to_string()),
        permalink: Some("https://fixture.slack.invalid/files/F0NOTES".to_string()),
        ..SlackFile::default()
    }];
    // A reply the next day stays in its thread's day.
    let mut late = message(86_400 + 60, "U0SELF", "_looks good_ to me");
    late.thread_ts = Some(ts(0));
    let mut reply = message(60, "U0ADA", "first reply ~maybe~");
    reply.thread_ts = Some(ts(0));
    let mut bot = message(120, "U0BOT", "build passed");
    bot.bot_id = Some("B0CI".to_string());
    bot.user = None;
    bot.username = Some("Fixture CI".to_string());
    MockSlackApi::new("T0FIX", "U0SELF")
        .with_page_size(1)
        .with_channel_page(vec![channel("C0GEN", "general")])
        .with_channel_page(vec![SlackChannel {
            id: "D0DM".to_string(),
            is_im: true,
            user: Some("U0BEA".to_string()),
            ..SlackChannel::default()
        }])
        .with_history(
            "C0GEN",
            vec![root.clone(), bot, message(86_400 + 30, "U0BEA", "next day")],
        )
        .with_thread("C0GEN", &ts(0), vec![root, reply, late])
        .with_history(
            "D0DM",
            vec![message(300, "U0BEA", "a private kestrel note")],
        )
        .with_user(user("U0ADA", "Fixture Ada"))
        .with_user(user("U0BEA", "Fixture Bea"))
        .with_user(user("U0SELF", "Fixture Self"))
        .with_file_text("F0NOTES", "rollout checklist: heron, kestrel")
}

/// Paging and cursor resume, threading, names, Markdown, reactions and
/// attachment text: a sync stopped after one page resumes from its cursor
/// after the store is reopened, never fetching the first page again; a
/// thread's replies (one of them a day later) are in the root's day with
/// their parent; mentions and authors are names; the attachment's text is
/// searchable.
#[tokio::test]
async fn slack_pages_resume_and_threads_names_markdown_and_attachments_land() {
    let fixture = StoreFixture::new();
    let store = fixture.open().await;
    let adapter = SlackAdapter::connect(workspace(), None).await.expect("connect");
    assert_eq!(adapter.partition(), Some("slack:T0FIX.U0SELF"));
    assert_eq!(adapter.source(), MESSAGES_SOURCE);

    let cursor = sync_adapter(&store, &adapter, 1).await.expect("first page");
    assert!(!cursor.complete);
    drop(store);
    let store = fixture.open().await;
    let cursor = sync_adapter(&store, &adapter, 10).await.expect("resume");
    assert!(cursor.complete);
    let lists: Vec<Option<String>> = adapter_calls(&adapter)
        .into_iter()
        .filter_map(|call| match call {
            SlackCall::Conversations { cursor } => Some(cursor),
            _ => None,
        })
        .collect();
    assert_eq!(
        lists,
        [None, Some("list-1".to_string())],
        "page 1 is never fetched again"
    );

    let all = transcripts(&store, &partition("slack:T0FIX.U0SELF")).await;
    let day = find(&all, "C0GEN/2026-10-20");
    assert_eq!(day.conversation.title, "#general · 2026-10-20");
    assert_eq!(day.conversation.source, MESSAGES_SOURCE);
    assert!(
        day.conversation.id.starts_with("msg-"),
        "an opaque store id: {}",
        day.conversation.id
    );
    let bodies: Vec<&str> = day.messages.iter().map(|m| m.message.body.as_str()).collect();
    assert_eq!(
        bodies,
        [
            "**Deploy** plan for #general with @Fixture Ada",
            "first reply ~~maybe~~",
            "build passed",
            "*looks good* to me",
        ]
    );
    let root = &day.messages[0];
    assert_eq!(root.message.author_display.as_deref(), Some("Fixture Bea"));
    assert_eq!(root.role, HistoryAuthorRole::OtherHuman);
    assert_eq!(root.reactions[0].label, ":eyes:");
    assert_eq!(
        root.attachments[0].extracted_text.as_deref(),
        Some("rollout checklist: heron, kestrel")
    );
    let late = &day.messages[3];
    assert_eq!(late.role, HistoryAuthorRole::SelfUser);
    assert_eq!(late.reply_to.as_deref(), Some(ts(0).as_str()));
    assert_eq!(late.message.thread_ref.as_deref(), Some(ts(0).as_str()));
    assert_eq!(day.messages[2].role, HistoryAuthorRole::Bot);
    assert_eq!(
        day.messages[2].message.author_display.as_deref(),
        Some("Fixture CI")
    );
    assert!(day.conversation.participants.contains(&"Fixture Ada".to_string()));
    // The next day holds only the message posted then, not the late reply.
    assert_eq!(find(&all, "C0GEN/2026-10-21").messages.len(), 1);
    let dm = find(&all, "D0DM/2026-10-20");
    assert_eq!(
        dm.conversation.title,
        "Direct message with Fixture Bea · 2026-10-20"
    );

    let query = ah_local_db::history::query::HistoryQuery::parse("checklist").expect("query");
    let hits = store
        .search(
            &query,
            &every_source(),
            10,
            &ah_local_db::history::Unfiltered,
        )
        .await
        .expect("search");
    assert_eq!(hits.hits.len(), 1, "the attachment text is found");
    assert!(
        hits.hits[0].snippet.contains("rollout checklist"),
        "{}",
        hits.hits[0].snippet
    );
}

/// The calls a double-backed adapter made (through the API it holds).
fn adapter_calls(adapter: &SlackAdapter<MockSlackApi>) -> Vec<SlackCall> {
    adapter.api().calls()
}

/// An incremental pass after a complete one reads only messages newer than
/// the newest one seen, and the store merges them into their day.
#[tokio::test]
async fn a_completed_slack_sync_continues_incrementally() {
    let fixture = StoreFixture::new();
    let store = fixture.open().await;
    let adapter = SlackAdapter::connect(workspace(), None).await.expect("connect");
    let cursor = sync_adapter(&store, &adapter, 10).await.expect("full pass");
    assert!(cursor.complete);
    store
        .reopen_sync_cursor(MESSAGES_SOURCE, adapter.partition())
        .await
        .expect("reopen");
    let before = adapter.api().calls().len();
    sync_adapter(&store, &adapter, 10).await.expect("incremental pass");
    let oldest: Vec<Option<String>> = adapter.api().calls()[before..]
        .iter()
        .filter_map(|call| match call {
            SlackCall::History { oldest, .. } => Some(oldest.clone()),
            _ => None,
        })
        .collect();
    assert!(!oldest.is_empty());
    assert!(
        oldest.iter().all(|o| o.as_deref() == Some(ts(86_400 + 60).as_str())),
        "{oldest:?}"
    );
    let all = transcripts(&store, &every_source()).await;
    assert_eq!(
        find(&all, "C0GEN/2026-10-20").messages.len(),
        4,
        "nothing duplicated"
    );
}

/// One partition per account: two workspaces of the same user land in two
/// partitions, and a credential that signs in as another account than the
/// pinned one is refused before anything is read.
#[tokio::test]
async fn each_slack_account_is_its_own_partition() {
    let fixture = StoreFixture::new();
    let store = fixture.open().await;
    let first = SlackAdapter::connect(workspace(), None).await.expect("first");
    let second_api = MockSlackApi::new("T0TWO", "U0SELF")
        .with_channel_page(vec![channel("C0GEN", "general")])
        .with_history(
            "C0GEN",
            vec![message(10, "U0SELF", "second workspace note")],
        );
    let second = SlackAdapter::connect(second_api, None).await.expect("second");
    sync_adapter(&store, &first, 10).await.expect("first sync");
    sync_adapter(&store, &second, 10).await.expect("second sync");
    let one = transcripts(&store, &partition("slack:T0FIX.U0SELF")).await;
    let two = transcripts(&store, &partition("slack:T0TWO.U0SELF")).await;
    assert_eq!(two.len(), 1);
    assert!(
        one.iter()
            .all(|t| t.conversation.partition.as_deref() == Some("slack:T0FIX.U0SELF"))
    );
    // The same channel id in two workspaces is two conversations.
    assert_ne!(
        find(&one, "C0GEN/2026-10-20").conversation.id,
        two[0].conversation.id
    );
    let sources = store.sources(&every_source()).await.expect("sources");
    let messages = sources.sources.iter().find(|s| s.source == MESSAGES_SOURCE).expect("messages");
    let names: Vec<&str> = messages.partitions.iter().map(|p| p.partition.as_str()).collect();
    assert_eq!(names, ["slack:T0FIX.U0SELF", "slack:T0TWO.U0SELF"]);

    let error = SlackAdapter::connect(workspace(), Some("T0OTHER.U0SELF"))
        .await
        .expect_err("pinned to another account");
    assert!(
        matches!(error, AdapterError::AccountMismatch { .. }),
        "{error}"
    );
}

/// An authentication failure mid-sync stops it with the cursor after the
/// last page written, and says it is an authentication failure; the next
/// sync resumes there.
#[tokio::test]
async fn a_slack_auth_failure_keeps_the_cursor() {
    let fixture = StoreFixture::new();
    let store = fixture.open().await;
    let adapter = SlackAdapter::connect(workspace(), None).await.expect("connect");
    sync_adapter(&store, &adapter, 1).await.expect("first page");
    adapter.api().fail_next(
        SlackCallKind::Conversations,
        AdapterError::Auth {
            platform: "slack",
            detail: "token_revoked".to_string(),
        },
    );
    let error = sync_adapter(&store, &adapter, 10).await.expect_err("revoked");
    let HistoryError::Adapter(text) = error else {
        panic!("not an adapter error: {error}");
    };
    assert_eq!(ah_history_adapters::split_adapter_error(&text).0, "auth");
    let cursor = store
        .sync_cursor(MESSAGES_SOURCE, adapter.partition())
        .await
        .expect("cursor")
        .expect("written");
    assert!(!cursor.complete);
    assert!(cursor.position.as_deref().is_some_and(|p| p.contains("list-1")));
    sync_adapter(&store, &adapter, 10).await.expect("resumed");
}

fn ok(body: serde_json::Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(body)
}

/// The real client against Slack's documented wire shapes: the token as a
/// bearer header, cursor pagination passed through, `429` with
/// `Retry-After` retried after the asked wait, `invalid_auth` an
/// authentication failure, and a body that is not Slack's envelope
/// malformed.
#[tokio::test]
async fn the_real_slack_client_speaks_the_web_api() {
    let server = MockServer::start().await;
    let token = "xoxp-0000-fixture-token";
    Mock::given(method("GET"))
        .and(path("/api/auth.test"))
        .and(header("authorization", format!("Bearer {token}").as_str()))
        .respond_with(ok(serde_json::json!({
            "ok": true, "team_id": "T0FIX", "user_id": "U0SELF", "team": "Fixture",
            "url": "https://fixture.slack.invalid/"
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/users.conversations"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "3"))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/users.conversations"))
        .and(query_param("cursor", "dXNlcjpVMDYx"))
        .respond_with(ok(serde_json::json!({"ok": true, "channels": [],
            "response_metadata": {"next_cursor": ""}})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/users.conversations"))
        .respond_with(ok(serde_json::json!({"ok": true,
            "channels": [{"id": "C0GEN", "name": "general"}],
            "response_metadata": {"next_cursor": "dXNlcjpVMDYx"}})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/conversations.history"))
        .and(query_param("channel", "C0GEN"))
        .respond_with(ok(serde_json::json!({"ok": true, "messages": [
            {"ts": ts(5), "user": "U0ADA", "text": "hello &lt;team&gt;"}
        ], "has_more": false})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/users.info"))
        .respond_with(ok(serde_json::json!({"ok": true, "user": {"id": "U0ADA",
            "profile": {"display_name": "Fixture Ada"}}})))
        .mount(&server)
        .await;
    let sleeper = Arc::new(RecordingSleeper::default());
    let api = RealSlackApi::new(
        &format!("{}/api", server.uri()),
        Secret::new(token),
        sleeper.clone(),
    )
    .expect("client");
    let adapter = SlackAdapter::connect(api, Some("T0FIX.U0SELF")).await.expect("connect");
    let first = adapter.page(None).await.expect("first page");
    assert!(!first.complete);
    assert_eq!(
        sleeper.waits(),
        [Duration::from_secs(3)],
        "the 429's Retry-After was honoured"
    );
    assert_eq!(
        first.conversations[0].messages[0].message.body,
        "hello <team>"
    );
    assert_eq!(
        first.conversations[0].messages[0].message.author_display.as_deref(),
        Some("Fixture Ada")
    );
    let second = adapter.page(first.next_position.as_deref()).await.expect("second page");
    assert!(second.complete);

    let refused = MockServer::start().await;
    Mock::given(path("/api/auth.test"))
        .respond_with(ok(
            serde_json::json!({"ok": false, "error": "invalid_auth"}),
        ))
        .mount(&refused)
        .await;
    let api = RealSlackApi::new(
        &format!("{}/api", refused.uri()),
        Secret::new(token),
        sleeper.clone(),
    )
    .expect("client");
    let error = SlackAdapter::connect(api, None).await.expect_err("refused");
    assert_eq!(
        error,
        AdapterError::Auth {
            platform: "slack",
            detail: "invalid_auth".to_string()
        }
    );
    assert!(!error.to_string().contains(token));

    let broken = MockServer::start().await;
    Mock::given(path("/api/users.conversations"))
        .respond_with(ResponseTemplate::new(200).set_body_string("<html>maintenance</html>"))
        .mount(&broken)
        .await;
    let api = RealSlackApi::new(
        &format!("{}/api", broken.uri()),
        Secret::new(token),
        sleeper,
    )
    .expect("client");
    let error = api.conversations(None).await.expect_err("not JSON");
    assert!(matches!(error, AdapterError::Malformed { .. }), "{error}");
}

/// A malformed message (an unparsable `ts`) is skipped, not fatal, and a
/// position another adapter wrote stops the sync instead of restarting it.
#[tokio::test]
async fn malformed_slack_data_is_contained() {
    let api = MockSlackApi::new("T0FIX", "U0SELF")
        .with_channel_page(vec![channel("C0GEN", "general")])
        .with_history(
            "C0GEN",
            vec![
                SlackMessage {
                    ts: "not-a-timestamp".to_string(),
                    text: "lost".to_string(),
                    ..SlackMessage::default()
                },
                message(10, "U0ADA", "kept"),
            ],
        );
    let adapter = SlackAdapter::connect(api, None).await.expect("connect");
    let page = adapter.page(None).await.expect("page");
    let bodies: Vec<&str> = page
        .conversations
        .iter()
        .flat_map(|c| c.messages.iter().map(|m| m.message.body.as_str()))
        .collect();
    assert_eq!(bodies, ["kept"]);
    let error = adapter.page(Some("{\"pageToken\":\"x\"}")).await.expect_err("foreign");
    assert!(matches!(error, AdapterError::Malformed { .. }), "{error}");
}

/// A file's text is a best effort: a file deleted or restricted since it was
/// posted (the file host answers `404`, or `403`) keeps its name without its
/// text, and the page and the sync go on; failing the page would stop the
/// account's sync at that message on every pass. A throttled file read
/// still ends the page, to be retried with the cursor kept.
#[tokio::test]
async fn an_unreadable_file_keeps_its_name_and_the_sync_goes_on() {
    let fixture = StoreFixture::new();
    let store = fixture.open().await;
    let adapter = SlackAdapter::connect(workspace(), None).await.expect("connect");
    adapter.api().fail_next(
        SlackCallKind::FileText,
        AdapterError::Status {
            platform: "slack",
            status: "404".to_string(),
            detail: String::new(),
        },
    );
    let cursor = sync_adapter(&store, &adapter, 10).await.expect("the sync goes on");
    assert!(cursor.complete);
    let all = transcripts(&store, &partition("slack:T0FIX.U0SELF")).await;
    let day = find(&all, "C0GEN/2026-10-20");
    let root = &day.messages[0];
    assert_eq!(root.attachments[0].name, "rollout.txt");
    assert_eq!(root.attachments[0].extracted_text, None);

    let fixture = StoreFixture::new();
    let store = fixture.open().await;
    let adapter = SlackAdapter::connect(workspace(), None).await.expect("connect");
    adapter.api().fail_next(
        SlackCallKind::FileText,
        AdapterError::RateLimited {
            platform: "slack",
            attempts: 6,
            retry_after: None,
        },
    );
    let error = sync_adapter(&store, &adapter, 10).await.expect_err("throttled");
    let HistoryError::Adapter(text) = error else {
        panic!("not an adapter error: {error}");
    };
    assert_eq!(
        ah_history_adapters::split_adapter_error(&text).0,
        "rate-limited"
    );
}
