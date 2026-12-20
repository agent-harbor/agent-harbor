// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An agent asks the Manager (`ah manager ask`, FM28 slice 1 of
//! `milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org`):
//! `specs/Manager-Agent.md` § Questions from the command line (FM-AREQ56) and
//! `specs/REST-Service/API.md` § Manager Conversations.
//!
//! - **An agent's question is the asking agent's conversation.** A session's
//!   capability token on `POST /manager/conversations` makes an `agent`
//!   conversation naming that session, whatever `origin` the body claims. It
//!   is answered like an operator's question, but it is left out of the
//!   default list, gets no inbox item for being started, and the ended turn
//!   of the Manager session that answered it is not an inbox item either.
//! - **A session's token reaches only what it asked.** Through the session
//!   listener, the one daemon port a sandbox reaches, the session reads,
//!   streams and adds `agent` turns to its own conversations; another
//!   session's and the operator's are `404`, and listing, settling,
//!   reopening and a Manager-authored turn are `403`.
//!
//! # Mocks
//!
//! One: the Manager's model is a `ScriptedManagerLlm`, which answers each
//! question's kick-off with a fixed text, because a real Manager would need
//! a model provider and an agent install the test cannot hold. Everything
//! else is real: the production server over SQLite and real HTTP, its
//! token-only session listener, sessions of its own session store with
//! capability tokens minted by its issuer, and a Manager session the server
//! recognizes by its launch contract (`tests/common/manager_ask_server.rs`).
//! No agent process runs, so the Manager session's ended turn is appended to
//! its events as its recorder appends one.

#[path = "common/manager_ask_server.rs"]
mod manager_ask_server;

use manager_ask_server::{AskServer, DUE, MANAGER_ANSWER};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

/// The turns' authors, in order.
fn authors(turns: &[Value]) -> Vec<String> {
    turns
        .iter()
        .map(|turn| turn["author"].as_str().unwrap_or("?").to_string())
        .collect()
}

/// A session's token on `POST /manager/conversations` makes an `agent`
/// conversation naming that session, whatever `origin` the body claims. The
/// Manager answers it like any question, but nothing announces it to the
/// operator: no other conversation gets a turn, the default list leaves it
/// out (`askedBy=<session>` and `origin=agent` list it), and the inbox gets
/// no item when it starts or when the Manager session that answered it ends
/// its turn.
///
/// Negative control: an operator conversation created the same way is in the
/// default list, and the ended turn of the Manager session that answered it
/// enters the inbox.
///
/// ☐ The main conversation (FM27 slice 5) is not built, so "no announcement
/// there" is checked as "no other conversation exists or got a turn".
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_agents_question_opens_a_conversation_that_is_never_announced_and_never_an_inbox_item() {
    let server = AskServer::start().await;
    let (asker, asker_token) = server.agent_session().await;

    // The negative control's conversation: the operator's, created the same
    // way (the same route, a message, no origin).
    let (status, operator) = server
        .operator(
            Method::POST,
            "/manager/conversations",
            Some(&json!({ "message": "Where is the inbox order specified?" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{operator}");
    let operator_id = operator["id"].as_str().expect("an id").to_string();
    assert_eq!(operator["origin"], "operator");
    assert!(operator["askedBy"].is_null(), "{operator}");

    // The agent asks, with a body that claims to be the operator.
    let (status, asked) = server
        .session(
            &asker_token,
            Method::POST,
            "/manager/conversations",
            Some(&json!({ "message": "Which spec owns the inbox order?", "origin": "operator" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{asked}");
    let asked_id = asked["id"].as_str().expect("an id").to_string();
    assert_eq!(asked["origin"], "agent", "{asked}");
    assert_eq!(asked["askedBy"], json!({ "sessionId": asker }), "{asked}");
    assert_eq!(asked["mandate"], "answer", "{asked}");
    assert_eq!(
        authors(asked["turns"].as_array().expect("turns")),
        vec!["agent"]
    );

    // Both are answered by the Manager, through the same turn path.
    let answered = server.answered(&asked_id).await;
    assert_eq!(authors(&answered), vec!["agent", "manager"], "{answered:?}");
    assert_eq!(answered[1]["text"], MANAGER_ANSWER);
    let answered = server.answered(&operator_id).await;
    assert_eq!(
        authors(&answered),
        vec!["operator", "manager"],
        "{answered:?}"
    );

    // Never announced: no other conversation exists, and the operator's
    // conversation got no turn for the agent's question.
    let mut every = server.listed("?state=all").await;
    every.extend(server.listed("?state=all&origin=agent").await);
    every.sort();
    let mut expected = vec![operator_id.clone(), asked_id.clone()];
    expected.sort();
    assert_eq!(every, expected, "only the two conversations exist");
    assert_eq!(
        answered.len(),
        2,
        "the operator's conversation got no announcement"
    );

    // Left out of the default list; listed with the asking session.
    assert_eq!(server.listed("").await, vec![operator_id.clone()]);
    assert_eq!(
        server.listed(&format!("?askedBy={asker}")).await,
        vec![asked_id.clone()]
    );
    assert_eq!(server.listed("?origin=agent").await, vec![asked_id.clone()]);
    let (other, _) = server.agent_session().await;
    assert!(server.listed(&format!("?askedBy={other}")).await.is_empty());

    // No inbox item for being started.
    let inbox = server.inbox_sessions().await;
    assert!(
        !inbox.contains(&asker),
        "the asking session got an inbox item: {inbox:?}"
    );

    // A Manager session answers each conversation with its own credential
    // (as `ah agent conversation reply` does) and then ends its turn.
    let (asked_fork, asked_fork_token) = server.manager_session().await;
    let (operator_fork, operator_fork_token) = server.manager_session().await;
    for (fork_token, id) in [
        (&asked_fork_token, &asked_id),
        (&operator_fork_token, &operator_id),
    ] {
        let (status, turn) = server
            .session(
                fork_token,
                Method::POST,
                &format!("/manager/conversations/{id}/turns"),
                Some(&json!({ "text": "Specs/Inbox-Prioritization.md owns it.", "author": "manager" })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{turn}");
    }
    server.end_turn(&asked_fork, "Answered the asking agent.").await;
    server.end_turn(&operator_fork, "Answered the developer.").await;

    // The negative control's ended turn enters the inbox...
    let deadline = tokio::time::Instant::now() + DUE;
    let inbox = loop {
        let inbox = server.inbox_sessions().await;
        if inbox.contains(&operator_fork) {
            break inbox;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the operator conversation's ended Manager turn never entered the inbox: {inbox:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    };
    // ...and the agent conversation's, recorded at the same time, does not.
    assert!(
        !inbox.contains(&asked_fork),
        "the agent conversation's ended Manager turn is an inbox item: {inbox:?}"
    );
    assert!(!inbox.contains(&asker), "{inbox:?}");
}

/// One SSE connection's frames, as `(event, data)`, read until `done` holds
/// or [`DUE`] passes.
async fn read_frames(
    response: reqwest::Response,
    done: impl Fn(&[(String, Value)]) -> bool,
) -> Vec<(String, Value)> {
    use futures::StreamExt as _;
    let mut bytes = response.bytes_stream();
    let mut buffer = String::new();
    let mut frames = Vec::new();
    let deadline = tokio::time::Instant::now() + DUE;
    while !done(&frames) {
        let chunk = tokio::time::timeout_at(deadline, bytes.next())
            .await
            .unwrap_or_else(|_| panic!("the stream stalled after {frames:?}"))
            .unwrap_or_else(|| panic!("the stream ended after {frames:?}"))
            .expect("a chunk");
        buffer.push_str(&String::from_utf8_lossy(&chunk));
        while let Some(end) = buffer.find("\n\n") {
            let raw: String = buffer.drain(..end + 2).collect();
            let (mut kind, mut data) = (String::new(), String::new());
            for line in raw.lines() {
                if let Some(value) = line.strip_prefix("event:") {
                    kind = value.trim().to_string();
                } else if let Some(value) = line.strip_prefix("data:") {
                    data.push_str(value.trim_start());
                }
            }
            if !kind.is_empty() {
                frames.push((
                    kind,
                    serde_json::from_str(&data).unwrap_or(Value::String(data)),
                ));
            }
        }
    }
    frames
}

/// With its token, on the session listener, a session reads its own
/// conversation, its turns and its events stream, and adds `agent` turns to
/// it. Another session's conversation and the operator's are `404` to it
/// (on every route, so it cannot even tell they exist); listing, settling,
/// reopening and posting a Manager-authored turn are `403`; `asker` with a
/// session token is `400`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_token_reads_and_follows_only_the_conversations_it_asked() {
    let server = AskServer::start().await;
    let (asker, token) = server.agent_session().await;
    let (_other, other_token) = server.agent_session().await;

    let ask = |token: String, message: &'static str| {
        let server = &server;
        async move {
            let (status, body) = server
                .session(
                    &token,
                    Method::POST,
                    "/manager/conversations",
                    Some(&json!({ "message": message })),
                )
                .await;
            assert_eq!(status, StatusCode::CREATED, "{body}");
            body["id"].as_str().expect("an id").to_string()
        }
    };
    let mine = ask(token.clone(), "Which spec owns the inbox order?").await;
    let theirs = ask(other_token.clone(), "Another session's question").await;
    let (status, operator) = server
        .operator(
            Method::POST,
            "/manager/conversations",
            Some(&json!({ "message": "the operator's" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{operator}");
    let operator = operator["id"].as_str().expect("an id").to_string();

    // It reads its own conversation and follows it live on its events.
    let (status, read) = server
        .session(
            &token,
            Method::GET,
            &format!("/manager/conversations/{mine}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{read}");
    assert_eq!(read["askedBy"]["sessionId"], asker);
    let events = server
        .http
        .get(format!(
            "{}/api/v1/manager/conversations/{mine}/events",
            server.session_base
        ))
        .header("authorization", format!("AhSessionToken {token}"))
        .send()
        .await
        .expect("open the events stream");
    assert_eq!(events.status(), StatusCode::OK);
    let frames = read_frames(events, |frames| {
        frames.iter().any(|(kind, data)| kind == "turn" && data["author"] == "manager")
    })
    .await;
    let turn_frames: Vec<&Value> =
        frames.iter().filter(|(kind, _)| kind == "turn").map(|(_, data)| data).collect();
    assert_eq!(turn_frames[0]["author"], "agent", "{frames:?}");
    assert!(
        turn_frames.iter().any(|turn| turn["text"] == MANAGER_ANSWER),
        "{frames:?}"
    );

    // It adds a follow-up, which is its own (`agent`) turn whatever the
    // body says, and the Manager answers it again.
    let (status, turn) = server
        .session(
            &token,
            Method::POST,
            &format!("/manager/conversations/{mine}/turns"),
            Some(&json!({ "text": "And who ranks it?" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{turn}");
    assert_eq!(turn["author"], "agent", "{turn}");
    let (status, turns) = server
        .session(
            &token,
            Method::GET,
            &format!("/manager/conversations/{mine}/turns"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{turns}");
    assert_eq!(turns["items"][2]["text"], "And who ranks it?");
    let deadline = tokio::time::Instant::now() + DUE;
    loop {
        let (_, turns) = server
            .session(
                &token,
                Method::GET,
                &format!("/manager/conversations/{mine}/turns?afterSeq=3"),
                None,
            )
            .await;
        if turns["items"]
            .as_array()
            .is_some_and(|items| items.iter().any(|t| t["author"] == "manager"))
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the follow-up got no answer: {turns}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }

    // Another session's conversation and the operator's are 404 on every
    // route it may call, read or write.
    for id in [&theirs, &operator] {
        for (method, path, body) in [
            (Method::GET, format!("/manager/conversations/{id}"), None),
            (
                Method::GET,
                format!("/manager/conversations/{id}/turns"),
                None,
            ),
            (
                Method::GET,
                format!("/manager/conversations/{id}/events"),
                None,
            ),
            (
                Method::POST,
                format!("/manager/conversations/{id}/turns"),
                Some(json!({ "text": "let me in" })),
            ),
        ] {
            let (status, body) = server.session(&token, method.clone(), &path, body.as_ref()).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{method} {path}: {body}");
        }
    }
    // Nothing was added to them.
    for id in [&theirs, &operator] {
        let (_, turns) = server
            .operator(
                Method::GET,
                &format!("/manager/conversations/{id}/turns"),
                None,
            )
            .await;
        assert!(
            turns["items"]
                .as_array()
                .expect("items")
                .iter()
                .all(|t| t["text"] != "let me in"),
            "{turns}"
        );
    }

    // The other conversation routes are 403, its own conversation included.
    for (method, path, body) in [
        (Method::GET, "/manager/conversations".to_string(), None),
        (
            Method::POST,
            format!("/manager/conversations/{mine}/settle"),
            Some(json!({})),
        ),
        (
            Method::POST,
            format!("/manager/conversations/{mine}/reopen"),
            None,
        ),
        (
            Method::POST,
            format!("/manager/conversations/{mine}/turns"),
            Some(json!({ "text": "I am the Manager", "author": "manager" })),
        ),
    ] {
        let (status, body) = server.session(&token, method.clone(), &path, body.as_ref()).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}: {body}");
    }
    let (_, read) = server
        .operator(Method::GET, &format!("/manager/conversations/{mine}"), None)
        .await;
    assert_eq!(read["state"], "active", "{read}");
    assert!(
        read["turns"]
            .as_array()
            .expect("turns")
            .iter()
            .all(|t| t["text"] != "I am the Manager"),
        "{read}"
    );

    // A session is its own asker: it cannot relay a label.
    let (status, body) = server
        .session(
            &token,
            Method::POST,
            "/manager/conversations",
            Some(&json!({ "message": "relayed?", "asker": "someone-else" })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    // A user relays an agent's question with `asker`: origin `agent`, the
    // label as its asker, out of the default list.
    let (status, relayed) = server
        .operator(
            Method::POST,
            "/manager/conversations",
            Some(&json!({ "message": "relayed question", "asker": "fleet-ask" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{relayed}");
    assert_eq!(relayed["origin"], "agent");
    assert_eq!(relayed["askedBy"], json!({ "label": "fleet-ask" }));
    assert_eq!(relayed["turns"][0]["author"], "agent");
    assert!(!server.listed("").await.contains(&relayed["id"].as_str().unwrap().to_string()));
}
