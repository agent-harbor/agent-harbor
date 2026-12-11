// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The rough notes' capturing user over HTTP (`specs/REST-Service/API.md`
//! § Voice Input, TTS, and Calls, `POST /api/v1/voice/notes`; approved
//! 2026-12-07 with the `unreviewed_note` inbox item): the hub keeps the user
//! who uploaded a note, a repeated id is the same note only for that user, and
//! another user's upload with an id the hub holds is refused with `409`. The
//! note is then one `unreviewed_note` item of that user's inbox alone
//! (§ Inbox), which no claim takes and which leaves when the note is deleted.
//! The Notes listing, `GET /api/v1/voice/notes`, holds the caller's own notes
//! as the inbox does, and the routes that name a note answer `404` for
//! another member's note (proposed 2026-12-08, notes are drafts).
//!
//! Alice is an organization operator and Bob a plain member, so Bob reaches
//! no note of Alice's whatever an operator may later be allowed.
//!
//! A real server on a real socket, with real JWTs of two users of one
//! organization, and the notes on a real temporary directory. The server is
//! built from `MockServerDependencies`, the in-memory database and stand-in
//! agents every REST integration test uses; nothing of the notes path is
//! stood in. No voice config is set, so transcription fails, and the hub
//! keeps the note with the reason, as it does for a phone whose hub has no
//! provider.
//!
//! The notes' directory is `$XDG_DATA_HOME/agent-harbor/voice-notes`
//! (`voice_notes::default_root`), which only Linux reads from the
//! environment, so the test runs on Linux. It is the only test of this
//! binary, so setting the variable for the process races with nothing.

#![cfg(target_os = "linux")]

use std::time::Duration;

use ah_rest_server::{
    DeploymentMode, Server, ServerConfig, mock_dependencies::MockServerDependencies,
};
use jsonwebtoken::{EncodingKey, Header, encode};
use reqwest::{Client, StatusCode};
use serde::Serialize;

const SECRET: &str = "voice-notes-users-test-secret-do-not-use";
const ORG: &str = "123e4567-e89b-12d3-a456-426614174000";
const NOTE: &str = "0f8c2a4e-1111-4c3b-9d0e-2a1b3c4d5e6f";
const BOB_NOTE: &str = "7d1e9b30-2222-4f6a-8c5d-3b2a1c0d9e8f";

#[derive(Serialize)]
struct Claims {
    sub: String,
    exp: usize,
    org_id: Option<String>,
    project_id: Option<String>,
    roles: Vec<String>,
}

fn token(user: &str) -> String {
    let claims = Claims {
        sub: user.to_string(),
        exp: (chrono::Utc::now() + chrono::Duration::hours(1)).timestamp() as usize,
        org_id: Some(ORG.to_string()),
        project_id: None,
        // Alice operates the organization; Bob is a member.
        roles: vec![
            if user == "alice" {
                "operator"
            } else {
                "member"
            }
            .to_string(),
        ],
    };
    encode(
        &Header::default(),
        &claims,
        &EncodingKey::from_secret(SECRET.as_bytes()),
    )
    .expect("encode JWT")
}

async fn spawn() -> (String, tokio::task::JoinHandle<()>) {
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(SECRET.to_string()),
        bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
        ..Default::default()
    };
    let deps = MockServerDependencies::new(config.clone()).await.expect("mock deps");
    let server = Server::with_state(config, deps.into_state()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let base = format!("http://{}", bound.local_addr());
    let handle = tokio::spawn(async move {
        bound.serve().await.expect("serve");
    });
    let client = Client::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while !client
        .get(format!("{base}/api/v1/healthz"))
        .send()
        .await
        .is_ok_and(|response| response.status().is_success())
    {
        assert!(tokio::time::Instant::now() < deadline, "server not healthy");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    (base, handle)
}

async fn upload(client: &Client, base: &str, user: &str, id: &str) -> reqwest::Response {
    client
        .post(format!("{base}/api/v1/voice/notes"))
        .bearer_auth(token(user))
        .header("Content-Type", "audio/wav")
        .header("X-AH-Note-Id", id)
        .header("X-AH-Captured-At", "2026-12-07T10:00:00Z")
        .header("X-AH-Surface", "phone-app")
        .body(b"RIFF\0\0\0\0WAVEfmt ".to_vec())
        .send()
        .await
        .expect("upload")
}

#[tokio::test]
async fn a_held_note_id_is_the_same_note_only_for_the_user_who_captured_it() {
    let data = tempfile::tempdir().expect("data dir");
    // The only test of this binary; the server is spawned after.
    std::env::set_var("XDG_DATA_HOME", data.path());
    let (base, handle) = spawn().await;
    let client = Client::new();

    let first = upload(&client, &base, "alice", NOTE).await;
    assert_eq!(first.status(), StatusCode::CREATED);

    // Alice's retry after a lost acknowledgement is her note again.
    let again = upload(&client, &base, "alice", NOTE).await;
    assert_eq!(again.status(), StatusCode::OK);
    let body: serde_json::Value = again.json().await.expect("json");
    assert_eq!(body["id"], NOTE);

    // Bob's upload with her id is refused, and leaves her note as it was.
    let refused = upload(&client, &base, "bob", NOTE).await;
    assert_eq!(refused.status(), StatusCode::CONFLICT);

    let listed: serde_json::Value = client
        .get(format!("{base}/api/v1/voice/notes?status=all"))
        .bearer_auth(token("alice"))
        .send()
        .await
        .expect("list")
        .json()
        .await
        .expect("json");
    let notes = listed["notes"].as_array().expect("notes");
    assert_eq!(notes.len(), 1, "{listed}");
    // The hub's bookkeeping stays out of the listing.
    assert!(notes[0].get("user").is_none(), "{listed}");
    assert!(notes[0].get("inbox_priority").is_none(), "{listed}");

    // A note on disk records its capturer.
    let record = std::fs::read_to_string(
        data.path()
            .join("agent-harbor/voice-notes")
            .join(ORG)
            .join(format!("{NOTE}.json")),
    )
    .expect("record");
    let record: serde_json::Value = serde_json::from_str(&record).expect("record json");
    assert_eq!(record["user"], "alice");
    assert_eq!(record["inbox_priority"], "low");

    // Her inbox lists the note as one item without a session, at `low`
    // (`specs/Inbox-Prioritization.md` § Inbox Items, `unreviewed_note`).
    let inbox = read_inbox(&client, &base, "alice", "").await;
    let item = inbox["items"]
        .as_array()
        .expect("items")
        .iter()
        .find(|item| item["kind"] == "unreviewed_note")
        .unwrap_or_else(|| panic!("her note is in her inbox: {inbox}"))
        .clone();
    assert_eq!(item["id"], format!("note:{NOTE}"));
    assert!(item.get("session").is_none(), "{item}");
    assert_eq!(item["priority"], "low");
    assert_eq!(item["enteredAt"], "2026-12-07T10:00:00Z");
    assert_eq!(item["note"]["id"], NOTE);
    assert_eq!(item["note"]["surface"], "phone-app");
    // No transcription provider: the excerpt is null and the explanation says so.
    assert_eq!(item["note"]["excerpt"], serde_json::Value::Null);
    let explanation = item["explanation"].as_str().expect("explanation");
    assert!(
        explanation.starts_with("Note · couldn't transcribe · waiting "),
        "{explanation}"
    );

    // Bob's inbox does not list it, nor does a read filtered to a project.
    let theirs = read_inbox(&client, &base, "bob", "").await;
    assert!(!mentions_note(&theirs), "{theirs}");
    let filtered = read_inbox(&client, &base, "alice", "?project_id=p-1").await;
    assert!(!mentions_note(&filtered), "{filtered}");

    // Nobody claims it: no session, no Manager (claim answers 404).
    let claim = client
        .post(format!("{base}/api/v1/inbox/items/note:{NOTE}/claim"))
        .bearer_auth(token("alice"))
        .json(&serde_json::json!({ "claimant": "evaluation-scheduler:test" }))
        .send()
        .await
        .expect("claim");
    assert_eq!(claim.status(), StatusCode::NOT_FOUND);

    // The Notes listing is the caller's own, as the inbox is: Bob's note is
    // listed to him alone, and hers to her alone.
    let bobs = upload(&client, &base, "bob", BOB_NOTE).await;
    assert_eq!(bobs.status(), StatusCode::CREATED);
    assert_eq!(listed_ids(&client, &base, "alice").await, vec![NOTE]);
    assert_eq!(listed_ids(&client, &base, "bob").await, vec![BOB_NOTE]);

    // Her note is not Bob's to play or delete: both answer as for a note the
    // hub does not have, and her note stays.
    let audio = client
        .get(format!("{base}/api/v1/voice/notes/{NOTE}/audio"))
        .bearer_auth(token("bob"))
        .send()
        .await
        .expect("audio");
    assert_eq!(audio.status(), StatusCode::NOT_FOUND);
    let not_his = client
        .delete(format!("{base}/api/v1/voice/notes/{NOTE}"))
        .bearer_auth(token("bob"))
        .send()
        .await
        .expect("delete");
    assert_eq!(not_his.status(), StatusCode::NOT_FOUND);
    assert_eq!(listed_ids(&client, &base, "alice").await, vec![NOTE]);
    // Her own audio route still serves her.
    let hers = client
        .get(format!("{base}/api/v1/voice/notes/{NOTE}/audio"))
        .bearer_auth(token("alice"))
        .send()
        .await
        .expect("audio");
    assert_eq!(hers.status(), StatusCode::OK);

    // Deleted, it leaves her inbox.
    let deleted = client
        .delete(format!("{base}/api/v1/voice/notes/{NOTE}"))
        .bearer_auth(token("alice"))
        .send()
        .await
        .expect("delete");
    assert_eq!(deleted.status(), StatusCode::NO_CONTENT);
    let after = read_inbox(&client, &base, "alice", "").await;
    assert!(!mentions_note(&after), "{after}");

    handle.abort();
}

/// The ids of the notes `GET /api/v1/voice/notes?status=all` lists to `user`.
async fn listed_ids(client: &Client, base: &str, user: &str) -> Vec<String> {
    let response = client
        .get(format!("{base}/api/v1/voice/notes?status=all"))
        .bearer_auth(token(user))
        .send()
        .await
        .expect("list");
    assert_eq!(response.status(), StatusCode::OK, "notes listed to {user}");
    let listed: serde_json::Value = response.json().await.expect("json");
    listed["notes"]
        .as_array()
        .expect("notes")
        .iter()
        .map(|note| note["id"].as_str().expect("id").to_string())
        .collect()
}

async fn read_inbox(client: &Client, base: &str, user: &str, query: &str) -> serde_json::Value {
    let response = client
        .get(format!("{base}/api/v1/inbox{query}"))
        .bearer_auth(token(user))
        .send()
        .await
        .expect("inbox");
    assert_eq!(response.status(), StatusCode::OK, "inbox read as {user}");
    response.json().await.expect("inbox json")
}

fn mentions_note(inbox: &serde_json::Value) -> bool {
    inbox["items"]
        .as_array()
        .is_some_and(|items| items.iter().any(|item| item["id"] == format!("note:{NOTE}")))
}
