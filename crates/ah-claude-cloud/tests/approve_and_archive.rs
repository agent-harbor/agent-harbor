// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The approval answer and the archive call of CLD-M4
//! (`specs/3rd-Party-Agents/Claude-Code-Web.md` § "Approvals: `ah cloud
//! approve`" and § "Archiving after landing (CLD-AREQ11)").
//!
//! # Mocks
//!
//! * The cloud-session API is the fixture server of `tests/common` (a real
//!   HTTP server on 127.0.0.1), for the reasons given there: the live account
//!   may not be written to, and answering an approval or archiving a session
//!   are writes. The `POST` answer is the hand-made `post_answer_201.json`.
//! * [`RecordingArchiver`] stands in for [`SessionArchiver`] in the gate
//!   tests: the gate's "verified" branch must be exercised, and no account is
//!   cleared on which a real session could be archived. The HTTP archiver
//!   itself is tested against the fixture server below.

mod common;

use std::sync::Mutex;

use ah_claude_cloud::archive::{ArchiveGate, ArchiveOutcome, SessionArchiver, archive_after_land};
use ah_claude_cloud::client::ApprovalAnswer;
use ah_claude_cloud::state::CloudState;
use ah_claude_cloud::token::{AccessToken, LoadedToken};
use ah_claude_cloud::{CloudClient, CloudError};
use axum::http::Method;
use common::{FAR_FUTURE_MS, FixtureServer, Route, TOKEN, fixture};
use serde_json::{Value, json};

const SESSION: &str = "session_01ApproveFixture";

fn client_for(server: &FixtureServer) -> CloudClient {
    CloudClient::with_token(
        server.base.clone(),
        LoadedToken {
            token: AccessToken::new(TOKEN),
            expires_at_ms: Some(FAR_FUTURE_MS),
        },
    )
    .expect("client")
}

#[tokio::test]
async fn approval_answer_posts_one_control_response() {
    let path = format!("/v1/code/sessions/{SESSION}/events");
    let server = FixtureServer::start(vec![Route::post(
        &path,
        201,
        fixture("post_answer_201.json"),
    )])
    .await;
    let client = client_for(&server);
    let answer = ApprovalAnswer::Allow {
        input: json!({"command": "cargo test -p x"}),
    };
    let outcome = client.post_control_response(SESSION, "req_7", &answer).await.expect("post");
    assert!(outcome.sequence_num.is_some());

    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, Method::POST);
    assert_eq!(requests[0].path, path);
    let body: Value = serde_json::from_str(&requests[0].body).expect("JSON body");
    assert_eq!(
        body,
        json!({"events": [{"payload": {"type": "control_response", "response": {
            "subtype": "success", "request_id": "req_7",
            "response": {"behavior": "allow", "updatedInput": {"command": "cargo test -p x"}}}}}]})
    );

    // A malformed id is refused before any request.
    let err = client.post_control_response("bad id", "req_7", &answer).await.unwrap_err();
    assert_eq!(err.code(), "invalid_session_id");
    assert_eq!(server.requests().len(), 1);
}

#[tokio::test]
async fn http_archiver_posts_an_empty_object() {
    let path = format!("/v1/code/sessions/{SESSION}/archive");
    let server = FixtureServer::start(vec![Route::post(&path, 200, "{}")]).await;
    let client = client_for(&server);
    SessionArchiver::archive(&client, SESSION).await.expect("archive");
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].path, path);
    assert_eq!(requests[0].body, "{}");
}

/// Records what it was asked to archive (see the module's `# Mocks`).
#[derive(Default)]
struct RecordingArchiver {
    archived: Mutex<Vec<String>>,
    fail: bool,
}

impl SessionArchiver for RecordingArchiver {
    fn archive<'a>(
        &'a self,
        session_id: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), CloudError>> + Send + 'a>>
    {
        Box::pin(async move {
            self.archived.lock().expect("archived").push(session_id.to_owned());
            if self.fail {
                Err(CloudError::Api {
                    status: 500,
                    message: "boom".into(),
                })
            } else {
                Ok(())
            }
        })
    }
}

#[tokio::test]
async fn archive_after_land_waits_for_a_verified_endpoint() {
    // The production gate: the endpoint is not verified, so nothing is
    // archived, whatever the session. (The CLD-M2 live check that flips
    // `ARCHIVE_ENDPOINT_VERIFIED` must update this test too.)
    assert!(!ArchiveGate::current().endpoint_verified);
    let archiver = RecordingArchiver::default();
    let outcome = archive_after_land(
        SESSION,
        CloudState::Finished,
        true,
        &archiver,
        ArchiveGate::current(),
    )
    .await
    .unwrap();
    assert!(
        matches!(outcome, ArchiveOutcome::Unavailable { .. }),
        "{outcome:?}"
    );
    assert!(archiver.archived.lock().unwrap().is_empty());

    // Once verified: only a landed, finished session is archived.
    let verified = ArchiveGate {
        endpoint_verified: true,
    };
    for (state, landed) in [
        (CloudState::Finished, false),
        (CloudState::Running, true),
        (CloudState::Idle, true),
        (CloudState::Failed, true),
    ] {
        let outcome =
            archive_after_land(SESSION, state, landed, &archiver, verified).await.unwrap();
        assert!(
            matches!(outcome, ArchiveOutcome::Skipped { .. }),
            "{state} {landed}"
        );
    }
    assert!(archiver.archived.lock().unwrap().is_empty());
    let outcome = archive_after_land(SESSION, CloudState::Finished, true, &archiver, verified)
        .await
        .unwrap();
    assert_eq!(outcome, ArchiveOutcome::Archived);
    assert_eq!(*archiver.archived.lock().unwrap(), vec![SESSION.to_owned()]);

    // A failed archive call is the error.
    let failing = RecordingArchiver {
        fail: true,
        ..RecordingArchiver::default()
    };
    let err = archive_after_land(SESSION, CloudState::Finished, true, &failing, verified)
        .await
        .unwrap_err();
    assert!(err.is_retryable());
}
