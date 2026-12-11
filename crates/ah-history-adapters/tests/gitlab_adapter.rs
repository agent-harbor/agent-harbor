// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS9: the GitLab history adapter (issues, merge requests, their
//! discussions) end to end into the real history store.
//!
//! Mock justification: no GitLab account may be used and no test may reach
//! the network. The adapter runs against `MockGitlabApi`, the deterministic
//! recording double of the adapter contract
//! (`specs/External-Conversation-Routing.md` § "Adapter Mock impl
//! contract"); the real REST client runs against a loopback `wiremock`
//! server answering in GitLab's documented shapes
//! (<https://docs.gitlab.com/api/rest/>): URL-encoded project paths, `Link`
//! pagination, `401`. Every project, user and note is an invented fixture.

mod support;

use std::sync::Arc;

use ah_domain_types::conversation::{FORUMS_SOURCE, HistoryAuthorRole};
use ah_history_adapters::doubles::gitlab::{GitlabCall, MockGitlabApi};
use ah_history_adapters::gitlab::{
    GitlabAdapter, GitlabDiscussion, GitlabItem, GitlabKind, GitlabNote, GitlabPosition,
    GitlabUser, RealGitlabApi,
};
use ah_history_adapters::{AdapterError, RecordingSleeper, Secret};
use ah_local_db::history::{HistoryAdapter as _, HistoryStore as _, sync_adapter};
use chrono::{DateTime, Duration, Utc};
use support::{StoreFixture, find, partition, transcripts};
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const PROJECT: &str = "fixture-group/heron";

fn at(hours: i64) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-10-20T08:00:00Z")
        .expect("time")
        .with_timezone(&Utc)
        + Duration::hours(hours)
}

fn user(id: u64, username: &str) -> GitlabUser {
    GitlabUser {
        id,
        username: username.to_string(),
        name: None,
        bot: None,
    }
}

fn item(iid: u64, title: &str, updated: i64) -> GitlabItem {
    GitlabItem {
        iid,
        title: title.to_string(),
        description: Some(format!("About {title}")),
        author: Some(user(7, "fixture-ada")),
        web_url: Some(format!("https://gitlab.invalid/{PROJECT}/-/issues/{iid}")),
        created_at: at(0),
        updated_at: at(updated),
        upvotes: 2,
        downvotes: 0,
    }
}

fn note(id: u64, author: GitlabUser, body: &str, hours: i64) -> GitlabNote {
    GitlabNote {
        id,
        body: body.to_string(),
        author: Some(author),
        created_at: at(hours),
        updated_at: None,
        system: false,
        position: None,
    }
}

/// Issues then merge requests, one per page, resumed after a reopen; each a
/// bounded thread whose discussion replies thread under the discussion's
/// first note; system notes are `bot`, the user's own notes `self`, a diff
/// note names its file and line; the partition is the user's id; the next
/// pass asks only for what changed after the newest update.
#[tokio::test]
async fn gitlab_threads_page_resume_and_thread_discussions() {
    let me = user(4242, "fixture-self");
    let mut diff = note(31, user(7, "fixture-ada"), "rename this", 3);
    diff.position = Some(GitlabPosition {
        new_path: Some("src/heron.rs".to_string()),
        new_line: Some(12),
    });
    let mut system = note(32, user(7, "fixture-ada"), "added ~review label", 3);
    system.system = true;
    let api = MockGitlabApi::new(4242, "fixture-self")
        .with_item(PROJECT, GitlabKind::Issues, item(5, "Heron feeder", 1))
        .with_item(PROJECT, GitlabKind::Issues, item(6, "Kestrel nest", 2))
        .with_item(PROJECT, GitlabKind::MergeRequests, item(9, "Feeder fix", 3))
        .with_discussions(
            PROJECT,
            GitlabKind::Issues,
            5,
            vec![GitlabDiscussion {
                id: "d1".to_string(),
                notes: vec![
                    note(11, user(7, "fixture-ada"), "Who takes it?", 1),
                    note(12, me.clone(), "I will.", 1),
                ],
            }],
        )
        .with_discussions(
            PROJECT,
            GitlabKind::MergeRequests,
            9,
            vec![
                GitlabDiscussion {
                    id: "d2".to_string(),
                    notes: vec![diff, note(33, me.clone(), "done", 4)],
                },
                GitlabDiscussion {
                    id: "d3".to_string(),
                    notes: vec![system],
                },
            ],
        );
    let fixture = StoreFixture::new();
    let store = fixture.open().await;
    let adapter = GitlabAdapter::connect(api, vec![PROJECT.to_string()], Some("4242"))
        .await
        .expect("connect");
    assert_eq!(adapter.partition(), Some("gitlab:4242"));
    assert_eq!(adapter.source(), FORUMS_SOURCE);
    sync_adapter(&store, &adapter, 1).await.expect("page 1");
    drop(store);
    let store = fixture.open().await;
    let cursor = sync_adapter(&store, &adapter, 10).await.expect("resume");
    assert!(cursor.complete);
    let all = transcripts(&store, &partition("gitlab:4242")).await;
    assert_eq!(all.len(), 3);
    let issue = find(&all, "fixture-group/heron#5");
    assert_eq!(
        issue.conversation.title,
        "Issue fixture-group/heron#5: Heron feeder"
    );
    assert_eq!(issue.messages[0].reactions[0].label, "thumbsup");
    assert_eq!(issue.messages[2].role, HistoryAuthorRole::SelfUser);
    assert_eq!(issue.messages[2].reply_to.as_deref(), Some("n11"));
    let merge = find(&all, "fixture-group/heron!9");
    let ids: Vec<&str> = merge.messages.iter().map(|m| m.id()).collect();
    assert_eq!(ids, ["body", "n31", "n32", "n33"]);
    assert!(merge.messages[1].message.body.starts_with("`src/heron.rs` line 12:"));
    assert_eq!(merge.messages[2].role, HistoryAuthorRole::Bot);
    assert_eq!(merge.messages[3].reply_to.as_deref(), Some("n31"));
    let listings = adapter
        .api()
        .calls()
        .into_iter()
        .filter(|c| matches!(c, GitlabCall::Items { .. }))
        .count();
    assert_eq!(
        listings, 3,
        "issues page 1, page 2, merge requests; page 1 not refetched"
    );
    store
        .reopen_sync_cursor(FORUMS_SOURCE, adapter.partition())
        .await
        .expect("reopen");
    sync_adapter(&store, &adapter, 10).await.expect("incremental");
    let since = adapter.api().calls().into_iter().rev().find_map(|c| match c {
        GitlabCall::Items { since, .. } => Some(since),
        _ => None,
    });
    assert_eq!(since, Some(Some(at(3))));
    let error = GitlabAdapter::connect(MockGitlabApi::new(4242, "fixture-self"), Vec::new(), None)
        .await
        .expect_err("no project");
    assert!(matches!(error, AdapterError::Config(_)), "{error}");
}

/// The real client: the project path as one URL-encoded segment, the bearer
/// token, `Link` pagination, discussions; `401` an auth failure.
#[tokio::test]
async fn the_real_gitlab_client_speaks_rest() {
    let server = MockServer::start().await;
    let auth = "Bearer glpat-fixture-token";
    Mock::given(method("GET"))
        .and(path("/api/v4/user"))
        .and(header("authorization", auth))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": 4242, "username": "fixture-self"
        })))
        .mount(&server)
        .await;
    let item_json = |iid: u64| {
        serde_json::json!({
            "iid": iid, "title": format!("Issue {iid}"), "description": "text",
            "author": {"id": 7, "username": "fixture-ada", "name": "Fixture Ada"},
            "created_at": "2026-10-20T08:00:00Z", "updated_at": "2026-10-20T09:00:00Z",
            "upvotes": 1, "downvotes": 0
        })
    };
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/fixture-group%2Fheron/issues"))
        .and(query_param("page", "2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([item_json(2)])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/projects/fixture-group%2Fheron/issues"))
        .and(query_param("order_by", "updated_at"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header(
                    "link",
                    format!(
                        "<{}/api/v4/projects/fixture-group%2Fheron/issues?page=2>; rel=\"next\"",
                        server.uri()
                    )
                    .as_str(),
                )
                .set_body_json(serde_json::json!([item_json(1)])),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(wiremock::matchers::path_regex(
            r"^/api/v4/projects/fixture-group%2Fheron/issues/\d+/discussions$",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"id": "d1", "notes": [{"id": 11, "body": "first", "system": false,
              "author": {"id": 7, "username": "fixture-ada"}, "created_at": "2026-10-20T08:30:00Z"}]}
        ])))
        .mount(&server)
        .await;
    let sleeper = Arc::new(RecordingSleeper::default());
    let api = RealGitlabApi::new(
        &format!("{}/api/v4", server.uri()),
        Secret::new("glpat-fixture-token"),
        sleeper.clone(),
    )
    .expect("client");
    let adapter = GitlabAdapter::connect(api, vec![PROJECT.to_string()], None)
        .await
        .expect("connect");
    let first = adapter.page(None).await.expect("page 1");
    assert!(!first.complete);
    assert_eq!(
        first.conversations[0].messages[0].message.author_display.as_deref(),
        Some("Fixture Ada")
    );
    assert_eq!(first.conversations[0].messages[1].message.body, "first");
    let second = adapter.page(first.next_position.as_deref()).await.expect("page 2");
    assert_eq!(
        second.conversations[0].conversation.title,
        "Issue fixture-group/heron#2: Issue 2"
    );

    let denied = MockServer::start().await;
    Mock::given(path("/api/v4/user"))
        .respond_with(ResponseTemplate::new(401).set_body_json(serde_json::json!({
            "message": "401 Unauthorized"
        })))
        .mount(&denied)
        .await;
    let api = RealGitlabApi::new(
        &format!("{}/api/v4", denied.uri()),
        Secret::new("expired"),
        sleeper,
    )
    .expect("client");
    let error = GitlabAdapter::connect(api, vec![PROJECT.to_string()], None)
        .await
        .expect_err("401");
    assert!(matches!(error, AdapterError::Auth { .. }), "{error}");
}

/// A discussion listing whose `Link: rel="next"` never ends is cut at the
/// page bound with what was read, rather than followed forever.
#[tokio::test]
async fn discussion_pages_that_never_end_are_cut_at_the_bound() {
    use ah_history_adapters::gitlab::GitlabApi as _;
    use ah_history_adapters::http::MAX_THREAD_PAGES;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(
            "/api/v4/projects/fixture-group%2Fheron/issues/3/discussions",
        ))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header(
                    "link",
                    format!(
                        "<{}/api/v4/projects/fixture-group%2Fheron/issues/3/discussions?page=2>; \
                         rel=\"next\"",
                        server.uri()
                    )
                    .as_str(),
                )
                .set_body_json(serde_json::json!([{"id": "d1", "notes": []}])),
        )
        .mount(&server)
        .await;
    let api = RealGitlabApi::new(
        &format!("{}/api/v4", server.uri()),
        Secret::new("glpat-fixture-token"),
        Arc::new(RecordingSleeper::default()),
    )
    .expect("client");
    let discussions = tokio::time::timeout(
        std::time::Duration::from_secs(60),
        api.discussions("fixture-group/heron", GitlabKind::Issues, 3),
    )
    .await
    .expect("the pages are bounded, not followed forever")
    .expect("discussions");
    assert_eq!(discussions.len(), MAX_THREAD_PAGES);
}

/// A description's or a note's text is kept whole up to its bound
/// (`MAX_NOTE_CHARS`, 131,072 characters), and only the votes someone cast
/// are reactions: a vote count of zero is no reaction.
#[tokio::test]
async fn long_notes_are_kept_whole_and_only_cast_votes_are_reactions() {
    let long = "The heron feeder needs a second perch. ".repeat(600);
    let mut heron = item(5, "Heron feeder", 1);
    heron.description = Some(long.clone());
    heron.upvotes = 0;
    heron.downvotes = 3;
    let api = MockGitlabApi::new(4242, "fixture-self").with_discussions(
        PROJECT,
        GitlabKind::Issues,
        5,
        vec![GitlabDiscussion {
            id: "d1".to_string(),
            notes: vec![note(11, user(7, "fixture-ada"), &long, 1)],
        }],
    );
    let adapter = GitlabAdapter::connect(api, vec![PROJECT.to_string()], None)
        .await
        .expect("connect");
    let votes = |thread: &ah_domain_types::conversation::ConversationTranscript| {
        thread.messages[0]
            .reactions
            .iter()
            .map(|reaction| (reaction.label.clone(), reaction.count))
            .collect::<Vec<_>>()
    };

    let thread = adapter.fetch_thread(PROJECT, GitlabKind::Issues, &heron).await.expect("thread");
    assert_eq!(thread.messages.len(), 2);
    assert_eq!(thread.messages[0].message.body, long.trim());
    assert_eq!(thread.messages[1].message.body, long.trim());
    assert_eq!(votes(&thread), [("thumbsdown".to_string(), 3)]);

    // `item` casts two upvotes and no downvote.
    let thread = adapter
        .fetch_thread(PROJECT, GitlabKind::Issues, &item(6, "Kestrel nest", 2))
        .await
        .expect("thread");
    assert_eq!(votes(&thread), [("thumbsup".to_string(), 2)]);
}
