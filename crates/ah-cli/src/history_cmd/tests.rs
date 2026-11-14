// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unit tests of `ah history`'s pure parts: how a session's credentials are
//! taken from the environment, the request encoding, the `ah chat-history`
//! view's mapping, the Markdown renderings and the MCP tool surface. The
//! daemon round trips are tested against a real daemon in
//! `tests/history_cli_e2e.rs` and in the sandbox (`tests/sandbox_repository_boundary.rs`).
//! No mocks.

use ah_domain_types::conversation::{
    Conversation, ConversationTranscript, ConversationUnit, HistoryAttachment, HistoryAuthorRole,
    HistoryMessage, HistorySearchHit, HistorySearchResults, HistorySourceSummary, HistorySources,
    HistoryThread, InboundMessage, ThreadBounds,
};

use super::client::{path_segment, query_string, session_credentials_from};
use super::*;

#[test]
#[serial_test::parallel(env)]
fn a_session_token_without_a_listener_fails_closed() {
    assert!(session_credentials_from(None, None).expect("outside").is_none());
    assert!(session_credentials_from(Some("  ".into()), None).expect("blank").is_none());
    let error = session_credentials_from(Some("fixture-token".into()), None).expect_err("no url");
    let message = format!("{error:#}");
    assert!(message.contains("AH_DAEMON_SESSION_URL"), "{message}");
    assert!(
        !message.contains("fixture-token"),
        "the token is never printed: {message}"
    );
    let (base, token) = session_credentials_from(
        Some("fixture-token".into()),
        Some("http://10.0.2.2:41000".into()),
    )
    .expect("parse")
    .expect("inside");
    assert_eq!(base, "http://10.0.2.2:41000/");
    assert_eq!(token.as_str(), "fixture-token");
    // The value a launched session really gets is the listener's `/api/v1`
    // (`SessionCapabilities`); its root is the same, so a call's `api/v1/…`
    // path is never doubled
    // (issues/2026-11-14-ah-history-in-a-daemon-launched-session-doubles-the-api-prefix.org,
    // closed).
    let real = ah_rest_server::data_auth::session_listener_url("10.0.2.2:41000".parse().unwrap());
    assert_eq!(real, "http://10.0.2.2:41000/api/v1");
    for spelling in [real.clone(), format!("{real}/")] {
        let (base, _) = session_credentials_from(Some("fixture-token".into()), Some(spelling))
            .expect("parse")
            .expect("inside");
        assert_eq!(base, "http://10.0.2.2:41000/");
    }
    for bad in [
        "https://x.invalid",
        "http://user:pw@127.0.0.1:1",
        "not a url",
    ] {
        assert!(
            session_credentials_from(Some("fixture-token".into()), Some(bad.into())).is_err(),
            "{bad}"
        );
    }
}

#[test]
#[serial_test::parallel(env)]
fn ids_and_queries_are_encoded() {
    assert_eq!(
        path_segment("gemini:alice@example.com:c 1/../x?y#z"),
        "gemini:alice@example.com:c%201%2F..%2Fx%3Fy%23z"
    );
    assert_eq!(
        query_string(&[
            ("q", Some("slate \"heron\" & co".to_string())),
            ("source", None),
            ("limit", Some("5".to_string())),
        ]),
        "q=slate+%22heron%22+%26+co&limit=5"
    );
}

/// The chat-history view matches `ah history`: `--kind chat` is the
/// `llm-chat-history` source, `coding` the `session-history` source, `all`
/// every source the caller may read; the service is the platform and the
/// browser profile a participant.
#[test]
#[serial_test::parallel(env)]
fn the_chat_history_view_maps_onto_history_filters() {
    let filter = chat_history_filter("chat", Some("chatgpt"), Some("alice@example.com"));
    assert_eq!(filter.sources, ["llm-chat-history"]);
    assert_eq!(filter.platform.as_deref(), Some("chatgpt"));
    assert_eq!(filter.participant.as_deref(), Some("alice@example.com"));
    assert_eq!(
        chat_history_filter("coding", None, None).sources,
        ["session-history"]
    );
    let all = chat_history_filter("all", Some("all"), Some(" "));
    assert!(all.sources.is_empty() && all.platform.is_none() && all.participant.is_none());

    let view = ChatHistoryView::Search {
        query: "heron".to_string(),
        kind: "chat".to_string(),
        service: None,
        browser_profile: None,
        limit: 7,
    };
    match view.history_command(true).command {
        HistoryCommands::Search(args) => {
            assert_eq!(args.query, "heron");
            assert_eq!(args.limit, 7);
            assert_eq!(args.filter.sources, ["llm-chat-history"]);
            assert_eq!(args.output.format(false), HistoryFormat::Json);
        }
        other => panic!("{other:?}"),
    }
    match (ChatHistoryView::Show {
        session_id: "s-1".to_string(),
    })
    .history_command(false)
    .command
    {
        HistoryCommands::Show(args) => {
            assert_eq!(args.conversation, "s-1");
            assert!(
                args.sources.is_empty(),
                "a show reads every source the token lists"
            );
            assert_eq!(args.output.format(false), HistoryFormat::Markdown);
        }
        other => panic!("{other:?}"),
    }
}

fn fixture_conversation() -> Conversation {
    Conversation {
        id: "conv-1".to_string(),
        source: "llm-chat-history".to_string(),
        partition: Some("chatgpt:fixture@example.invalid".to_string()),
        platform: "chatgpt".to_string(),
        platform_conversation_id: None,
        unit: ConversationUnit::BoundedThread,
        title: "A\ntitle".to_string(),
        participants: vec!["fixture@example.invalid".to_string(), "chatgpt".to_string()],
        first_activity: Some("2026-10-25T08:00:00.000Z".to_string()),
        last_activity: Some("2026-10-25T09:00:00.000Z".to_string()),
        message_count: 2,
        url: Some("https://chat.example.invalid/c/1".to_string()),
    }
}

fn fixture_message(id: &str, role: HistoryAuthorRole, body: &str) -> HistoryMessage {
    HistoryMessage {
        message: InboundMessage {
            channel_type: "chatgpt".to_string(),
            platform_message_id: id.to_string(),
            platform_chat_id: "conv-1".to_string(),
            platform_user_id: "self".to_string(),
            author_display: None,
            body: body.to_string(),
            timestamp: 0,
            thread_ref: None,
        },
        role,
        platform_time: Some("2026-10-25T08:00:00.000Z".to_string()),
        edited_at: None,
        reply_to: None,
        reactions: Vec::new(),
        attachments: Vec::new(),
        model: None,
    }
}

#[test]
#[serial_test::parallel(env)]
fn renderings_are_markdown_documents() {
    let mut answer = fixture_message("1", HistoryAuthorRole::Llm, "Use **zstd** first.");
    answer.attachments.push(HistoryAttachment {
        name: "Source A".to_string(),
        media_type: Some("web".to_string()),
        url: Some("https://source.example.invalid/a".to_string()),
        extracted_text: Some("cited\nspan".to_string()),
    });
    let transcript = ConversationTranscript {
        conversation: fixture_conversation(),
        messages: vec![
            fixture_message("0", HistoryAuthorRole::SelfUser, "How?"),
            answer,
        ],
    };
    let shown = render::transcript(&transcript);
    assert!(shown.starts_with("# A title\n"), "{shown}");
    assert!(shown.contains("- Conversation: `conv-1`"));
    assert!(shown.contains("- Partition: chatgpt:fixture@example.invalid"));
    assert!(shown.contains("## You · message `0`"));
    assert!(shown.contains("## Assistant · message `1`"));
    assert!(shown.contains("Use **zstd** first."));
    assert!(shown.contains("- Source A <https://source.example.invalid/a>: cited span"));

    let thread = HistoryThread::around(
        transcript.clone(),
        "1",
        ThreadBounds::clamped(Some(0), Some(0)),
    )
    .expect("thread");
    let shown = render::thread(&thread);
    assert!(shown.contains("_Earlier messages are not shown._"));
    assert!(
        shown.contains("message `1` · 2026-10-25T08:00:00.000Z · anchor"),
        "{shown}"
    );
    assert!(!shown.contains("How?"));

    let results = HistorySearchResults {
        query: "zstd".to_string(),
        sources: vec!["llm-chat-history".to_string()],
        hits: vec![HistorySearchHit {
            conversation: fixture_conversation(),
            matched_message: Some("1".to_string()),
            snippet: "Use **zstd**\nfirst.".to_string(),
            score: 2.0,
        }],
    };
    let shown = render::search(&results);
    assert!(shown.contains("1. **A title** `conv-1`"), "{shown}");
    assert!(shown.contains("   > Use **zstd** first."));
    assert!(shown.contains("`ah history thread conv-1 --message 1`"));
    let empty = render::search(&HistorySearchResults {
        hits: Vec::new(),
        ..results
    });
    assert!(empty.contains("No conversation matches."));

    let shown = render::sources(&HistorySources {
        sources: vec![HistorySourceSummary {
            source: "session-history".to_string(),
            conversations: 1,
            partitions: Vec::new(),
            last_activity: None,
        }],
    });
    assert!(
        shown.contains("- **session-history**: 1 conversation\n"),
        "{shown}"
    );
}

#[test]
#[serial_test::parallel(env)]
fn the_mcp_tools_are_the_five_history_operations() {
    let tools = mcp::tool_definitions();
    let names: Vec<&str> = tools.iter().filter_map(|tool| tool["name"].as_str()).collect();
    // Five since SDS17 added `screen_activity_search`. `mcp.rs`'s own module
    // documentation was updated with it ("five tools: ... and (SDS17)
    // `screen_activity_search`") and this guard was not, so it failed on
    // `Rust tests | aarch64-darwin` reporting the real surface as the wrong
    // one. The list stays exhaustive and ordered on purpose: that is what
    // catches a SIXTH tool appearing without a decision, which is the thing
    // this test is for.
    assert_eq!(
        names,
        [
            "history_list_sources",
            "history_search",
            "history_get_conversation",
            "history_get_thread",
            "screen_activity_search"
        ]
    );
    for tool in &tools {
        assert_eq!(tool["inputSchema"]["type"], "object", "{tool}");
        assert_eq!(tool["inputSchema"]["additionalProperties"], false, "{tool}");
    }
    assert_eq!(
        tools[1]["inputSchema"]["required"],
        serde_json::json!(["query"])
    );
    assert_eq!(
        tools[3]["inputSchema"]["required"],
        serde_json::json!(["conversation_id", "message_id"])
    );
}
