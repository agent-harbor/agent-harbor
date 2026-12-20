// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Where a turn of a Manager conversation goes (`specs/Manager-Agent.md`
//! § The turn router; FM27 slice 2 and FM28 slice 1 of
//! `milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org`).
//!
//! ☐ The FM27 turn router (one function choosing the sticky session or a
//! fresh fork, and starting the FM-AREQ28 distillation session for an
//! operator turn) is not built yet. The turn path that exists is
//! `handlers::manager_conversations::answer_question`: every question, the
//! operator's or an asking agent's, from either route, is answered by a
//! Manager fork given the conversation kick-off
//! (`crate::manager_conversation_reply`), and no turn starts a distillation
//! session. This file tests that path; the router's own test
//! (`a_turn_after_the_stickiness_window_lands_in_a_new_fork`) and the
//! positive control below ("an operator turn starts one") wait for it.
//!
//! # Mocks
//!
//! One: the Manager's model is a `ScriptedManagerLlm`, which answers each
//! kick-off with a fixed text and records it, because a real Manager would
//! need a model provider and an agent install the test cannot hold. The
//! server, its HTTP routes, its session store and the sessions' capability
//! tokens are real (`tests/common/manager_ask_server.rs`). No manual clock
//! is needed while the stickiness window is not built.

#[path = "common/manager_ask_server.rs"]
mod manager_ask_server;

use manager_ask_server::{AskServer, MANAGER_ANSWER};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

/// The ids of every session the server holds.
async fn session_ids(server: &AskServer) -> Vec<String> {
    let (status, body) = server.operator(Method::GET, "/sessions", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let mut ids: Vec<String> = body["items"]
        .as_array()
        .expect("items")
        .iter()
        .filter_map(|session| session["id"].as_str().map(str::to_string))
        .collect();
    ids.sort();
    ids
}

/// The kick-offs the scripted Manager was given, in order.
fn kickoffs(server: &AskServer) -> Vec<String> {
    server.llm.recorded_prompts().into_iter().map(|(_, prompt)| prompt).collect()
}

/// Wait until conversation `id` holds `count` Manager turns; its turns.
async fn manager_turns(server: &AskServer, id: &str, count: usize) -> Vec<Value> {
    let deadline = tokio::time::Instant::now() + manager_ask_server::DUE;
    loop {
        let (_, turns) = server
            .operator(
                Method::GET,
                &format!("/manager/conversations/{id}/turns"),
                None,
            )
            .await;
        let turns = turns["items"].as_array().cloned().unwrap_or_default();
        if turns.iter().filter(|turn| turn["author"] == "manager").count() >= count {
            return turns;
        }
        assert!(tokio::time::Instant::now() < deadline, "{id} has {turns:?}");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

/// An asking agent's turns (its question and its follow-up) go through the
/// same turn path as the operator's: each is answered by a Manager fork
/// whose kick-off names the conversation, and presents it as the asking
/// agent's, not the developer's. No agent turn starts a distillation
/// session: the server holds no session it did not hold before, and the
/// conversation's stream has no `distill` lineage.
///
/// Mutations that turn it red: leaving an agent's turn out of the turn
/// path (no answer), and recording it as an operator turn (the kick-off
/// calls it the developer's).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_agent_turn_starts_no_distillation_session() {
    let server = AskServer::start().await;
    let (asker, token) = server.agent_session().await;
    let before = session_ids(&server).await;

    // The same setup for both senders: a question, then a follow-up.
    let (status, operator) = server
        .operator(
            Method::POST,
            "/manager/conversations",
            Some(&json!({ "message": "OPERATOR-Q1" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{operator}");
    let operator = operator["id"].as_str().expect("an id").to_string();
    let (status, asked) = server
        .session(
            &token,
            Method::POST,
            "/manager/conversations",
            Some(&json!({ "message": "AGENT-Q1" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{asked}");
    let asked = asked["id"].as_str().expect("an id").to_string();
    manager_turns(&server, &operator, 1).await;
    manager_turns(&server, &asked, 1).await;
    let (status, _) = server
        .operator(
            Method::POST,
            &format!("/manager/conversations/{operator}/turns"),
            Some(&json!({ "text": "OPERATOR-Q2" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, _) = server
        .session(
            &token,
            Method::POST,
            &format!("/manager/conversations/{asked}/turns"),
            Some(&json!({ "text": "AGENT-Q2" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let operator_turns = manager_turns(&server, &operator, 2).await;
    let asked_turns = manager_turns(&server, &asked, 2).await;

    // Every question was answered through the one turn path.
    let pattern = |turns: &[Value]| {
        turns
            .iter()
            .map(|t| t["author"].as_str().unwrap_or("?").to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        pattern(&operator_turns),
        ["operator", "manager", "operator", "manager"]
    );
    assert_eq!(
        pattern(&asked_turns),
        ["agent", "manager", "agent", "manager"]
    );
    assert!(
        asked_turns
            .iter()
            .filter(|t| t["author"] == "manager")
            .all(|t| t["text"] == MANAGER_ANSWER)
    );

    // One kick-off per question; an agent's names the conversation and its
    // asker, and gives the turn as the asking agent's.
    let kickoffs = kickoffs(&server);
    assert_eq!(kickoffs.len(), 4, "one fork per question: {kickoffs:#?}");
    let for_turn = |text: &str| {
        kickoffs
            .iter()
            .filter(|prompt| prompt.trim_end().ends_with(text))
            .cloned()
            .collect::<Vec<_>>()
    };
    for question in ["AGENT-Q1", "AGENT-Q2"] {
        let prompts = for_turn(question);
        assert_eq!(prompts.len(), 1, "{question}: {kickoffs:#?}");
        let prompt = &prompts[0];
        assert!(prompt.contains(&asked), "{prompt}");
        assert!(
            prompt.contains(&format!("asked by the agent of session {asker}")),
            "{prompt}"
        );
        assert!(prompt.contains("— asking agent"), "{prompt}");
        assert!(!prompt.contains("— developer"), "{prompt}");
    }
    for question in ["OPERATOR-Q1", "OPERATOR-Q2"] {
        let prompts = for_turn(question);
        assert_eq!(prompts.len(), 1, "{question}: {kickoffs:#?}");
        assert!(prompts[0].contains("— developer"), "{}", prompts[0]);
    }

    // No distillation session: no session was added, and no routing
    // decision of either conversation is a distillation.
    assert_eq!(
        session_ids(&server).await,
        before,
        "a turn started a session"
    );
    for id in [&asked, &operator] {
        let response = server
            .http
            .get(format!(
                "{}/api/v1/manager/conversations/{id}/events",
                server.base
            ))
            .send()
            .await
            .expect("open the events stream");
        assert_eq!(response.status(), StatusCode::OK);
        let body = read_until_turns(response, 4).await;
        assert!(!body.contains("\"distill\""), "{id}: {body}");
    }
}

/// The raw SSE text of a stream, read until it holds `turns` turn frames.
async fn read_until_turns(response: reqwest::Response, turns: usize) -> String {
    use futures::StreamExt as _;
    let mut bytes = response.bytes_stream();
    let mut text = String::new();
    let deadline = tokio::time::Instant::now() + manager_ask_server::DUE;
    while text.matches("event: turn").count() + text.matches("event:turn").count() < turns {
        let chunk = tokio::time::timeout_at(deadline, bytes.next())
            .await
            .unwrap_or_else(|_| panic!("the stream stalled: {text}"))
            .unwrap_or_else(|| panic!("the stream ended: {text}"))
            .expect("a chunk");
        text.push_str(&String::from_utf8_lossy(&chunk));
    }
    text
}
