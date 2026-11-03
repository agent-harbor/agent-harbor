// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Sharing **M7** — the Share Control Manage panel's roster endpoints:
//! `DELETE /api/v1/sessions/{id}/participants/{participant_id}` (Remove) and
//! `PATCH  /api/v1/sessions/{id}/participants/{participant_id}` (Downgrade).
//!
//! These drive the real REST surface behind the Manage panel's per-participant
//! Remove / Downgrade actions: a Remove appends a `Left` roster transition and a
//! Downgrade re-emits the participant with `Untrusted` trust, both reflected by
//! the next `GET /participants` read (the panel's roster source). A collaborator
//! is seeded directly into the durable event stream (the OSS server has no
//! owner-vs-grantee impersonation credential, so a non-owner cannot be added
//! over the prompt path — the seam mirrors M0/M6).
//!
//! @tag session-sharing
//! @tag rest-api
//! @tag integration
//! @spec specs/Session-Sharing.md

use std::net::TcpListener;
use std::sync::Arc;
use std::time::Duration;

use ah_rest_api_contract::{
    Participant, ParticipantKind, ParticipantOrigin, ParticipantTransition, ParticipantTrust,
    SessionEvent,
};
use ah_rest_server::models::SessionStore;
use ah_rest_server::{
    DeploymentMode, Server, ServerConfig, mock_dependencies::MockServerDependencies,
};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use serial_test::serial;
use tokio::task::JoinHandle;

struct RunningServer {
    base_url: String,
    store: Arc<dyn SessionStore>,
    handle: JoinHandle<()>,
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn spawn_server() -> RunningServer {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral");
    let addr = listener.local_addr().expect("local addr");
    drop(listener);

    let config = ServerConfig {
        bind_addr: addr,
        deployment_mode: DeploymentMode::SingleUser,
        enable_cors: true,
        ..Default::default()
    };
    let deps = MockServerDependencies::new(config.clone()).await.expect("mock deps");
    let state = deps.into_state();
    // Keep a handle to the shared session store so the test can seed roster
    // events the impersonation-free prompt path cannot.
    let store = state.session_store.clone();
    let server = Server::with_state(config, state).await.expect("server");
    let base_url = format!("http://{addr}");
    let handle = tokio::spawn(async move {
        server.run().await.expect("server run");
    });
    wait_for_health(&base_url).await;
    RunningServer {
        base_url,
        store,
        handle,
    }
}

async fn wait_for_health(base_url: &str) {
    let client = Client::new();
    let healthz = format!("{base_url}/api/v1/healthz");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(response) = client.get(&healthz).send().await {
            if response.status().is_success() {
                return;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "server did not become healthy at {healthz}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn create_session(client: &Client, base_url: &str) -> String {
    let response = client
        .post(format!("{base_url}/api/v1/sessions"))
        .json(&json!({ "prompt": "share-control roster endpoints" }))
        .send()
        .await
        .expect("create session request");
    assert!(
        response.status().is_success(),
        "session must be created, got {}",
        response.status()
    );
    let body: Value = response.json().await.expect("create session json");
    body["session_id"].as_str().expect("session_id in response").to_string()
}

fn collaborator(id: &str, name: &str) -> Participant {
    Participant {
        participant_id: id.to_string(),
        kind: ParticipantKind::Collaborator,
        display_name: name.to_string(),
        ah_user_id: Some(id.to_string()),
        trust: ParticipantTrust::Trusted,
        origin: ParticipantOrigin::default(),
    }
}

async fn get_participants(client: &Client, base_url: &str, session_id: &str) -> Value {
    let response = client
        .get(format!(
            "{base_url}/api/v1/sessions/{session_id}/participants"
        ))
        .send()
        .await
        .expect("get participants");
    assert_eq!(response.status(), StatusCode::OK);
    response.json().await.expect("participants json")
}

/// The Manage panel's Remove and Downgrade both take effect on the durable
/// roster and are reflected in the next participant read.
#[tokio::test]
#[serial]
async fn e2e_manage_panel_participant_remove_and_downgrade() {
    let server = spawn_server().await;
    let client = Client::new();
    let base_url = server.base_url.clone();

    let session_id = create_session(&client, &base_url).await;

    // Seed two collaborators onto the roster (as if they had opened drive links).
    for (id, name) in [("bob", "Bob"), ("carol", "Carol")] {
        server
            .store
            .add_session_event(
                &session_id,
                SessionEvent::participant(
                    &collaborator(id, name),
                    ParticipantTransition::Joined,
                    1,
                ),
            )
            .await
            .expect("seed participant");
    }

    // Both are active on the roster, after the Owner, who always is.
    let roster = get_participants(&client, &base_url, &session_id).await;
    let participants = roster["participants"].as_array().expect("participants array");
    assert_eq!(
        participants.iter().map(|p| p["participant_id"].as_str()).collect::<Vec<_>>(),
        vec![Some("owner"), Some("bob"), Some("carol")]
    );
    assert!(participants.iter().all(|p| p["state"] == "active"));
    assert!(participants.iter().all(|p| p["trust"] == "trusted"));

    // Downgrade Bob → the PATCH re-emits him with untrusted trust; still active.
    let patch = client
        .patch(format!(
            "{base_url}/api/v1/sessions/{session_id}/participants/bob"
        ))
        .json(&json!({ "toMode": "view" }))
        .send()
        .await
        .expect("downgrade request");
    assert_eq!(patch.status(), StatusCode::OK);
    let updated: Value = patch.json().await.expect("downgrade json");
    assert_eq!(updated["trust"], "untrusted");
    assert_eq!(updated["state"], "active");

    let roster = get_participants(&client, &base_url, &session_id).await;
    let bob = roster["participants"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["participant_id"] == "bob")
        .expect("bob still on roster");
    assert_eq!(
        bob["trust"], "untrusted",
        "downgrade persisted to the roster"
    );
    assert_eq!(
        bob["state"], "active",
        "downgrade keeps the participant on the roster"
    );

    // Remove Carol → the DELETE appends a Left transition.
    let del = client
        .delete(format!(
            "{base_url}/api/v1/sessions/{session_id}/participants/carol"
        ))
        .send()
        .await
        .expect("remove request");
    assert_eq!(del.status(), StatusCode::NO_CONTENT);

    let roster = get_participants(&client, &base_url, &session_id).await;
    let carol = roster["participants"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["participant_id"] == "carol")
        .expect("carol still folded on roster");
    assert_eq!(carol["state"], "left", "remove marks the participant left");

    // Removing an unknown participant is a 404.
    let missing = client
        .delete(format!(
            "{base_url}/api/v1/sessions/{session_id}/participants/nobody"
        ))
        .send()
        .await
        .expect("remove unknown request");
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
}
