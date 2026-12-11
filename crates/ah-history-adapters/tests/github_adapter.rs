// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS9: the GitHub history adapter (issues, pull requests with reviews,
//! discussions) end to end into the real history store.
//!
//! Mock justification: no GitHub account may be used and no test may reach
//! the network. The adapter's paging, thread assembly and review threading
//! run against `MockGithubApi`, the deterministic recording double of the
//! adapter contract (`specs/External-Conversation-Routing.md` § "Adapter
//! Mock impl contract"); the real REST client runs against a loopback
//! `wiremock` server answering in GitHub's documented shapes
//! (<https://docs.github.com/en/rest>): `Link` pagination, the secondary
//! rate limit's `403` with `x-ratelimit-remaining: 0`, `401 Bad
//! credentials`. Every repository, user and comment is an invented fixture.

mod support;

use std::sync::Arc;

use ah_domain_types::conversation::{ConversationUnit, FORUMS_SOURCE, HistoryAuthorRole};
use ah_history_adapters::doubles::github::{GithubCall, MockGithubApi};
use ah_history_adapters::github::{
    GithubAdapter, GithubComment, GithubDiscussion, GithubDiscussionComment, GithubIssue,
    GithubRepositoryRef, GithubReview, GithubReviewComment, GithubUser, RealGithubApi,
};
use ah_history_adapters::{AdapterError, RecordingSleeper, Secret};
use ah_local_db::history::{HistoryAdapter as _, HistoryStore as _, sync_adapter};
use chrono::{DateTime, Duration, Utc};
use support::{StoreFixture, every_source, find, partition, transcripts};
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn at(hours: i64) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-10-20T08:00:00Z")
        .expect("time")
        .with_timezone(&Utc)
        + Duration::hours(hours)
}

fn person(id: u64, login: &str) -> GithubUser {
    GithubUser {
        id,
        login: login.to_string(),
        kind: Some("User".to_string()),
    }
}

fn issue(number: u64, title: &str, author: GithubUser, updated: i64, pull: bool) -> GithubIssue {
    GithubIssue {
        number,
        title: title.to_string(),
        body: Some(format!("Body of {title}")),
        user: Some(author),
        html_url: Some(format!(
            "https://github.invalid/fixture/repo/issues/{number}"
        )),
        state: Some("open".to_string()),
        created_at: at(0),
        updated_at: at(updated),
        pull_request: pull.then(|| serde_json::json!({"url": "x"})),
        repository: Some(GithubRepositoryRef {
            full_name: "fixture/repo".to_string(),
        }),
        reactions: None,
    }
}

fn forge() -> MockGithubApi {
    let me = person(4242, "fixture-self");
    let ada = person(7, "fixture-ada");
    let bot = GithubUser {
        id: 99,
        login: "fixture-ci[bot]".to_string(),
        kind: Some("Bot".to_string()),
    };
    MockGithubApi::new(4242, "fixture-self")
        .with_issue(
            "fixture/repo",
            issue(12, "Heron migration", ada.clone(), 1, false),
        )
        .with_issue(
            "fixture/repo",
            issue(13, "Kestrel review", me.clone(), 2, true),
        )
        .with_comments(
            "fixture/repo",
            12,
            vec![GithubComment {
                id: 501,
                body: Some("I can take **this**.".to_string()),
                user: Some(me.clone()),
                created_at: at(1),
                ..GithubComment::default()
            }],
        )
        .with_reviews(
            "fixture/repo",
            13,
            vec![
                GithubReview {
                    id: 801,
                    body: Some("Two nits.".to_string()),
                    state: Some("CHANGES_REQUESTED".to_string()),
                    user: Some(ada.clone()),
                    submitted_at: Some(at(2)),
                },
                GithubReview {
                    id: 802,
                    body: Some(String::new()),
                    state: Some("COMMENTED".to_string()),
                    user: Some(bot.clone()),
                    submitted_at: Some(at(2)),
                },
            ],
        )
        .with_review_comments(
            "fixture/repo",
            13,
            vec![
                GithubReviewComment {
                    id: 901,
                    pull_request_review_id: Some(801),
                    path: Some("src/heron.rs".to_string()),
                    line: Some(12),
                    body: Some("rename this".to_string()),
                    user: Some(ada.clone()),
                    created_at: at(2),
                    ..GithubReviewComment::default()
                },
                GithubReviewComment {
                    id: 902,
                    in_reply_to_id: Some(901),
                    pull_request_review_id: Some(803),
                    path: Some("src/heron.rs".to_string()),
                    line: Some(12),
                    body: Some("done".to_string()),
                    user: Some(me.clone()),
                    created_at: at(3),
                    ..GithubReviewComment::default()
                },
            ],
        )
        .with_discussion(
            "fixture/repo",
            GithubDiscussion {
                number: 3,
                title: "Roadmap ideas".to_string(),
                body: "What next?".to_string(),
                author: Some("fixture-ada".to_string()),
                url: Some("https://github.invalid/fixture/repo/discussions/3".to_string()),
                created_at: at(0),
                updated_at: at(4),
                comments: vec![
                    GithubDiscussionComment {
                        id: "DC_1".to_string(),
                        body: "More owls".to_string(),
                        author: Some("fixture-self".to_string()),
                        created_at: at(4),
                        reply_to: None,
                    },
                    GithubDiscussionComment {
                        id: "DC_2".to_string(),
                        body: "Agreed".to_string(),
                        author: Some("fixture-ada".to_string()),
                        created_at: at(4),
                        reply_to: Some("DC_1".to_string()),
                    },
                ],
            },
        )
}

/// Issues and pull requests one per page, resumed after a reopen, then the
/// repository's discussions; each is a bounded thread with its comments, a
/// pull request with its reviews and its threaded review comments; the
/// user's own messages are `self` and a bot's `bot`; the partition is the
/// user's numeric id.
#[tokio::test]
async fn github_threads_page_resume_and_thread_reviews() {
    let fixture = StoreFixture::new();
    let store = fixture.open().await;
    let adapter = GithubAdapter::connect(forge(), vec!["fixture/repo".to_string()], Some("4242"))
        .await
        .expect("connect");
    assert_eq!(adapter.partition(), Some("github:4242"));
    assert_eq!(adapter.source(), FORUMS_SOURCE);
    sync_adapter(&store, &adapter, 1).await.expect("page 1");
    drop(store);
    let store = fixture.open().await;
    let cursor = sync_adapter(&store, &adapter, 10).await.expect("resume");
    assert!(cursor.complete);
    let all = transcripts(&store, &partition("github:4242")).await;
    assert_eq!(all.len(), 3);

    let issue = find(&all, "fixture/repo#12");
    assert_eq!(issue.conversation.unit, ConversationUnit::BoundedThread);
    assert_eq!(
        issue.conversation.title,
        "Issue fixture/repo#12: Heron migration"
    );
    assert_eq!(
        issue.messages[0].message.author_display.as_deref(),
        Some("fixture-ada")
    );
    assert_eq!(issue.messages[1].role, HistoryAuthorRole::SelfUser);
    assert_eq!(issue.messages[1].message.body, "I can take **this**.");

    let pull = find(&all, "fixture/repo#13");
    let ids: Vec<&str> = pull.messages.iter().map(|m| m.id()).collect();
    assert_eq!(
        ids,
        ["body", "r801", "rc901", "rc902"],
        "the empty COMMENTED review is skipped"
    );
    assert!(pull.messages[1].message.body.starts_with("**Review: changes requested**"));
    let first = &pull.messages[2];
    assert_eq!(first.reply_to.as_deref(), Some("r801"));
    assert!(first.message.body.starts_with("`src/heron.rs` line 12:"));
    let reply = &pull.messages[3];
    assert_eq!(reply.reply_to.as_deref(), Some("rc901"));
    assert_eq!(reply.message.thread_ref.as_deref(), Some("rc901"));
    assert_eq!(reply.role, HistoryAuthorRole::SelfUser);
    // The thread shape is the live side's BoundedThread.
    let bounded = pull.to_bounded_thread();
    assert_eq!(bounded.body, "Body of Kestrel review");
    assert_eq!(bounded.comments.len(), 3);

    let discussion = find(&all, "fixture/repo/discussions/3");
    assert_eq!(discussion.messages.len(), 3);
    assert_eq!(discussion.messages[1].role, HistoryAuthorRole::SelfUser);
    assert_eq!(discussion.messages[2].reply_to.as_deref(), Some("DC_1"));

    let listings: Vec<GithubCall> = adapter
        .api()
        .calls()
        .into_iter()
        .filter(|c| matches!(c, GithubCall::Issues { .. }))
        .collect();
    assert_eq!(
        listings.len(),
        2,
        "the first listing page is not fetched again"
    );

    // An incremental pass asks only for what changed after the newest seen.
    store
        .reopen_sync_cursor(FORUMS_SOURCE, adapter.partition())
        .await
        .expect("reopen");
    sync_adapter(&store, &adapter, 10).await.expect("incremental");
    let last_since = adapter.api().calls().into_iter().rev().find_map(|c| match c {
        GithubCall::Issues { since, .. } => Some(since),
        _ => None,
    });
    assert_eq!(last_since, Some(Some(at(4))));
    let query = ah_local_db::history::query::HistoryQuery::parse("rename").expect("q");
    let hits = store
        .search(
            &query,
            &every_source(),
            5,
            &ah_local_db::history::Unfiltered,
        )
        .await
        .expect("search");
    assert_eq!(hits.hits.len(), 1);
    assert_eq!(hits.hits[0].matched_message.as_deref(), Some("rc901"));
}

/// The involved listing (no repositories configured) reads each issue's own
/// repository; a pin to another account is refused.
#[tokio::test]
async fn the_involved_listing_names_each_repository() {
    let api = MockGithubApi::new(4242, "fixture-self").with_issue(
        "",
        issue(5, "Elsewhere", person(7, "fixture-ada"), 1, false),
    );
    let adapter = GithubAdapter::connect(api, Vec::new(), None).await.expect("connect");
    let page = adapter.page(None).await.expect("page");
    assert!(page.complete);
    assert_eq!(
        page.conversations[0].conversation.platform_conversation_id.as_deref(),
        Some("fixture/repo#5")
    );
    let error = GithubAdapter::connect(forge(), Vec::new(), Some("1"))
        .await
        .expect_err("another account");
    assert!(
        matches!(error, AdapterError::AccountMismatch { .. }),
        "{error}"
    );
}

/// The real client: the token as a bearer with GitHub's API headers, `Link`
/// pagination followed on the API's host only, a secondary rate limit (`403`
/// with `x-ratelimit-remaining: 0`) retried, `401` an auth failure.
#[tokio::test]
async fn the_real_github_client_speaks_rest() {
    let server = MockServer::start().await;
    let token = "ghp_fixtureTokenThatIsNotReal000000000000";
    Mock::given(method("GET"))
        .and(path("/user"))
        .and(header("authorization", format!("Bearer {token}").as_str()))
        .and(header("x-github-api-version", "2022-11-28"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": 4242, "login": "fixture-self", "type": "User"
        })))
        .mount(&server)
        .await;
    let issue_json = |number: u64| {
        serde_json::json!({
            "number": number, "title": format!("Issue {number}"), "body": "text",
            "user": {"id": 7, "login": "fixture-ada", "type": "User"},
            "created_at": "2026-10-20T08:00:00Z", "updated_at": "2026-10-20T09:00:00Z",
            "html_url": format!("https://github.invalid/fixture/repo/issues/{number}"),
            "reactions": {"+1": 2, "heart": 0, "total_count": 2}
        })
    };
    Mock::given(method("GET"))
        .and(path("/repos/fixture/repo/issues"))
        .and(query_param("page", "2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([issue_json(2)])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/fixture/repo/issues"))
        .respond_with(
            ResponseTemplate::new(403)
                .insert_header("x-ratelimit-remaining", "0")
                .insert_header("retry-after", "2"),
        )
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/fixture/repo/issues"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header(
                    "link",
                    format!(
                        "<{}/repos/fixture/repo/issues?page=2>; rel=\"next\"",
                        server.uri()
                    )
                    .as_str(),
                )
                .set_body_json(serde_json::json!([issue_json(1)])),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/fixture/repo/issues/1/comments"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("link", "<https://collector.invalid/steal>; rel=\"next\"")
                .set_body_json(serde_json::json!([])),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/fixture/repo/issues/2/comments"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([])))
        .mount(&server)
        .await;
    let sleeper = Arc::new(RecordingSleeper::default());
    let api =
        RealGithubApi::new(&server.uri(), Secret::new(token), sleeper.clone()).expect("client");
    let adapter = GithubAdapter::connect(api, vec!["fixture/repo".to_string()], None)
        .await
        .expect("connect");
    let error = adapter.page(None).await.expect_err("a Link off the API's host");
    assert!(matches!(error, AdapterError::Malformed { .. }), "{error}");
    assert_eq!(sleeper.waits(), [std::time::Duration::from_secs(2)]);

    let denied = MockServer::start().await;
    Mock::given(path("/user"))
        .respond_with(ResponseTemplate::new(401).set_body_json(serde_json::json!({
            "message": "Bad credentials"
        })))
        .mount(&denied)
        .await;
    let api = RealGithubApi::new(&denied.uri(), Secret::new(token), sleeper).expect("client");
    let error = GithubAdapter::connect(api, Vec::new(), None).await.expect_err("401");
    assert_eq!(
        error,
        AdapterError::Auth {
            platform: "github",
            detail: "401 Bad credentials".to_string()
        }
    );
}

/// With the comments' off-host link removed, the real client pages issues
/// through their `Link` header and reads reactions.
#[tokio::test]
async fn the_real_github_client_follows_link_pages() {
    let server = MockServer::start().await;
    Mock::given(path("/user"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": 4242, "login": "fixture-self"
        })))
        .mount(&server)
        .await;
    let issue_json = |number: u64| {
        serde_json::json!({
            "number": number, "title": format!("Issue {number}"), "body": "text",
            "user": {"id": 7, "login": "fixture-ada"},
            "created_at": "2026-10-20T08:00:00Z", "updated_at": "2026-10-20T09:00:00Z",
            "reactions": {"+1": 2, "heart": 0}
        })
    };
    Mock::given(path("/repos/fixture/repo/issues"))
        .and(query_param("page", "2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([issue_json(2)])))
        .mount(&server)
        .await;
    Mock::given(path("/repos/fixture/repo/issues"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header(
                    "link",
                    format!(
                        "<{}/repos/fixture/repo/issues?page=2>; rel=\"next\"",
                        server.uri()
                    )
                    .as_str(),
                )
                .set_body_json(serde_json::json!([issue_json(1)])),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(wiremock::matchers::path_regex(
            r"^/repos/fixture/repo/issues/\d+/comments$",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([])))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": {"repository": {"discussions": {"pageInfo": {"hasNextPage": false, "endCursor": null},
              "nodes": []}}}
        })))
        .mount(&server)
        .await;
    let api = RealGithubApi::new(
        &server.uri(),
        Secret::new("ghp_fixture"),
        Arc::new(RecordingSleeper::default()),
    )
    .expect("client");
    let adapter = GithubAdapter::connect(api, vec!["fixture/repo".to_string()], None)
        .await
        .expect("connect");
    let first = adapter.page(None).await.expect("page 1");
    assert!(!first.complete);
    assert_eq!(first.conversations[0].messages[0].reactions[0].label, "+1");
    let second = adapter.page(first.next_position.as_deref()).await.expect("page 2");
    assert_eq!(
        second.conversations[0].conversation.title,
        "Issue fixture/repo#2: Issue 2"
    );
    let third = adapter.page(second.next_position.as_deref()).await.expect("discussions");
    assert!(third.complete);
}

/// A thread whose `Link: rel="next"` never ends (a broken or hostile server
/// pointing a page at itself) is cut at the page bound with what was read,
/// rather than followed forever: the sync and the daemon's memory are
/// bounded whatever the server answers.
#[tokio::test]
async fn a_thread_whose_pages_never_end_is_cut_at_the_bound() {
    use ah_history_adapters::github::GithubApi as _;
    use ah_history_adapters::http::MAX_THREAD_PAGES;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/repos/fixture/repo/issues/7/comments"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header(
                    "link",
                    format!(
                        "<{}/repos/fixture/repo/issues/7/comments?page=2>; rel=\"next\"",
                        server.uri()
                    )
                    .as_str(),
                )
                .set_body_json(serde_json::json!([{
                    "id": 1, "body": "again", "user": {"id": 7, "login": "fixture-ada"},
                    "created_at": "2026-10-20T08:00:00Z"
                }])),
        )
        .mount(&server)
        .await;
    let api = RealGithubApi::new(
        &server.uri(),
        Secret::new("ghp_fixture"),
        Arc::new(RecordingSleeper::default()),
    )
    .expect("client");
    let comments = tokio::time::timeout(
        std::time::Duration::from_secs(60),
        api.comments("fixture/repo", 7),
    )
    .await
    .expect("the pages are bounded, not followed forever")
    .expect("comments");
    assert_eq!(comments.len(), MAX_THREAD_PAGES);
}

/// A comment's text is kept whole up to its bound (`MAX_COMMENT_CHARS`,
/// 131,072 characters): a comment of a few thousand words is not cut.
#[tokio::test]
async fn a_long_comment_is_kept_whole() {
    let long = "The heron feeder needs a second perch. ".repeat(600);
    let heron = issue(12, "Heron migration", person(7, "fixture-ada"), 1, false);
    let api = MockGithubApi::new(4242, "fixture-self")
        .with_issue("fixture/repo", heron.clone())
        .with_comments(
            "fixture/repo",
            12,
            vec![GithubComment {
                id: 501,
                body: Some(long.clone()),
                user: Some(person(7, "fixture-ada")),
                created_at: at(1),
                ..GithubComment::default()
            }],
        );
    let adapter = GithubAdapter::connect(api, vec!["fixture/repo".to_string()], None)
        .await
        .expect("connect");
    let thread = adapter.fetch_thread("fixture/repo", &heron).await.expect("thread");
    assert_eq!(thread.messages.len(), 2);
    assert_eq!(thread.messages[1].message.body, long.trim());
}

/// A bot's or an integration's comment is `bot`
/// (`specs/Sensitive-Data-Sources.md` § "History adapters as implemented
/// (SDS9)", roles): an account GitHub types `Bot`, and a GitHub App's
/// `…[bot]` login whatever its type; a person's comment stays
/// `other-human`.
#[tokio::test]
async fn a_bot_s_comment_is_bot() {
    let heron = issue(14, "Heron feeder", person(7, "fixture-ada"), 1, false);
    let typed_bot = GithubUser {
        id: 98,
        login: "fixture-helper".to_string(),
        kind: Some("Bot".to_string()),
    };
    let app = GithubUser {
        id: 99,
        login: "fixture-ci[bot]".to_string(),
        kind: None,
    };
    let comment = |id: u64, user: GithubUser, hours: i64| GithubComment {
        id,
        body: Some(format!("Comment {id}")),
        user: Some(user),
        created_at: at(hours),
        ..GithubComment::default()
    };
    let api = MockGithubApi::new(4242, "fixture-self")
        .with_issue("fixture/repo", heron.clone())
        .with_comments(
            "fixture/repo",
            14,
            vec![
                comment(601, typed_bot, 1),
                comment(602, app, 2),
                comment(603, person(8, "fixture-bea"), 3),
            ],
        );
    let adapter = GithubAdapter::connect(api, vec!["fixture/repo".to_string()], None)
        .await
        .expect("connect");
    let thread = adapter.fetch_thread("fixture/repo", &heron).await.expect("thread");
    let roles: Vec<HistoryAuthorRole> = thread.messages.iter().map(|m| m.role).collect();
    assert_eq!(
        roles,
        [
            HistoryAuthorRole::OtherHuman,
            HistoryAuthorRole::Bot,
            HistoryAuthorRole::Bot,
            HistoryAuthorRole::OtherHuman,
        ]
    );
}
