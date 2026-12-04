// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Production HTTP boundary regressions for honest structured-prompt delivery.
//!
//! Controller doubles provide deterministic acknowledgement/refusal/races at
//! the provider boundary. The shared harness supplies local authorization and
//! unused services; HTTP/WebSocket handling, SQLite, journal finalization and
//! history/admission accounting remain real. Actual provider lifetime and editor
//! integration are covered by the editor's official scenario acceptance.

use std::{
    collections::BTreeSet,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use ah_local_db::{
    CreateFeedbackRequestParams, CreateTaskParams, FeedbackRequestStore, FeedbackStatus,
    FeedbackType, NewSessionDelivery, SessionDeliveryClaim, SessionDeliveryCompletion,
    SessionDeliveryEvent, SessionDeliveryState, SessionDeliveryStore, TaskId, TaskStore,
    TenantContext,
};
use ah_rest_api_contract::{SessionEvent, SessionLogLevel, SessionStatus};
use ah_rest_server::dependencies::TaskController;
use ah_rest_server::models::SessionStore;
use async_trait::async_trait;
use futures::{SinkExt, StreamExt};
use serde_json::json;
use sqlx::Row;
// Line-framed ACP I/O is used only by the Unix-domain-socket route below, which
// is itself `#[cfg(unix)]`. Leaving the imports unconditional made this target
// fail the repo-wide Clippy hook (`-D unused-imports`, `-D dead-code`) on every
// non-Unix host — the same reason `tests/cgroup-enforcement/tests/enforcement_e2e.rs`
// gates its imports alongside the items that need them.
#[cfg(unix)]
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio_tungstenite::tungstenite::Message as WsMessage;

mod common;
#[path = "common/failure_log.rs"]
mod failure_log;

use common::rest_harness::RestHarness;
use failure_log::FailureLog;

const COMPLETE_REST_RECONCILIATION_ENDPOINT: &str =
    "POST /api/v1/sessions/{param}/delivery-operations/{param}/reconcile";
const COMPLETE_REST_RECONCILIATION_SCENARIOS: &[&str] = &[
    "rest_reconciliation_finalizes_without_transport_and_records_audit",
    "not_delivered_reconciliation_revokes_stale_launcher_replay_state",
    "durable_reconciliation_requires_task_steer_and_preserves_uncertain_on_denial",
];

fn verify_complete_rest_reconciliation_linkage() -> anyhow::Result<()> {
    let matrix_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/unified-e2e/complete-rest-coverage.yaml");
    let matrix: serde_yaml::Value = serde_yaml::from_str(&std::fs::read_to_string(&matrix_path)?)?;
    let endpoints = matrix["endpoints"]
        .as_sequence()
        .ok_or_else(|| anyhow::anyhow!("{} has no endpoint sequence", matrix_path.display()))?;
    let entry = endpoints
        .iter()
        .find(|entry| entry["endpoint"].as_str() == Some(COMPLETE_REST_RECONCILIATION_ENDPOINT))
        .ok_or_else(|| {
            anyhow::anyhow!("coverage matrix is missing {COMPLETE_REST_RECONCILIATION_ENDPOINT}")
        })?;
    let linked = entry["scenarios"].as_sequence().ok_or_else(|| {
        anyhow::anyhow!(
            "{COMPLETE_REST_RECONCILIATION_ENDPOINT} has no executable scenario linkage"
        )
    })?;
    let linked_names = linked
        .iter()
        .map(|scenario| {
            scenario.as_str().ok_or_else(|| {
                anyhow::anyhow!(
                    "{COMPLETE_REST_RECONCILIATION_ENDPOINT} has a non-string scenario: {scenario:?}"
                )
            })
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    let linked_set = linked_names.iter().copied().collect::<BTreeSet<_>>();
    let expected_set =
        COMPLETE_REST_RECONCILIATION_SCENARIOS.iter().copied().collect::<BTreeSet<_>>();
    anyhow::ensure!(
        linked_names.len() == linked_set.len(),
        "{COMPLETE_REST_RECONCILIATION_ENDPOINT} has duplicate scenario linkage: {linked_names:?}"
    );
    anyhow::ensure!(
        linked_set == expected_set,
        "{COMPLETE_REST_RECONCILIATION_ENDPOINT} scenario linkage differs: expected \
         {expected_set:?}, found {linked_set:?}"
    );
    Ok(())
}

/// A live session with neither a structured-prompt consumer nor a recorder
/// connection: no transport can reach it, which is the only shape delivery
/// still refuses once it falls back to the PTY.
struct UnreachableSessionController;

#[async_trait]
impl TaskController for UnreachableSessionController {
    async fn stop_task(&self, _session_id: &str) -> anyhow::Result<()> {
        Ok(())
    }
}

/// A one-turn launcher: no structured-prompt consumer, but its recorder is
/// connected, so terminal delivery succeeds.
#[derive(Default)]
struct TerminalOnlyController {
    terminal: tokio::sync::Mutex<Vec<(String, String)>>,
}

#[async_trait]
impl TaskController for TerminalOnlyController {
    async fn stop_task(&self, _session_id: &str) -> anyhow::Result<()> {
        Ok(())
    }

    async fn inject_message(&self, session_id: &str, message: &str) -> anyhow::Result<()> {
        self.terminal.lock().await.push((session_id.to_string(), message.to_string()));
        Ok(())
    }
}

impl TerminalOnlyController {
    async fn terminal(&self) -> Vec<(String, String)> {
        self.terminal.lock().await.clone()
    }
}

#[derive(Default)]
struct ReconciliationController {
    revocations: AtomicUsize,
    prompts: Mutex<Vec<String>>,
}

#[async_trait]
impl TaskController for ReconciliationController {
    async fn stop_task(&self, _session_id: &str) -> anyhow::Result<()> {
        Ok(())
    }

    async fn revoke_structured_prompt(&self, _session_id: &str) -> bool {
        self.revocations.fetch_add(1, Ordering::SeqCst);
        true
    }

    async fn structured_prompt_ready(&self, _session_id: &str) -> bool {
        true
    }

    async fn send_prompt(
        &self,
        _session_id: &str,
        message: &str,
    ) -> Result<(), ah_core::structured_prompt::StructuredPromptDeliveryError> {
        self.prompts.lock().expect("prompt recorder lock").push(message.to_string());
        Ok(())
    }
}

struct RejectingController;

#[async_trait]
impl TaskController for RejectingController {
    async fn stop_task(&self, _session_id: &str) -> anyhow::Result<()> {
        Ok(())
    }

    async fn structured_prompt_ready(&self, _session_id: &str) -> bool {
        true
    }

    async fn send_prompt(
        &self,
        session_id: &str,
        _message: &str,
    ) -> Result<(), ah_core::structured_prompt::StructuredPromptDeliveryError> {
        Err(
            ah_core::structured_prompt::StructuredPromptDeliveryError::Rejected {
                session_id: session_id.to_string(),
                detail: "consumer declined before dispatch".to_string(),
            },
        )
    }
}

#[derive(Default)]
struct BlockingController {
    calls: AtomicUsize,
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

#[async_trait]
impl TaskController for BlockingController {
    async fn stop_task(&self, _session_id: &str) -> anyhow::Result<()> {
        Ok(())
    }

    async fn structured_prompt_ready(&self, _session_id: &str) -> bool {
        true
    }

    async fn send_prompt(
        &self,
        _session_id: &str,
        _message: &str,
    ) -> Result<(), ah_core::structured_prompt::StructuredPromptDeliveryError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.entered.notify_one();
        self.release.notified().await;
        Ok(())
    }
}

#[derive(Default)]
struct AcceptingController {
    prompts: Mutex<Vec<String>>,
}

#[tokio::test]
async fn direct_session_typed_identical_turns_retain_cumulative_context_limit() {
    let controller = Arc::new(AcceptingController::default());
    let harness = RestHarness::start(controller.clone()).await;
    let client = reqwest::Client::new();
    let initial = "λ".repeat(1_000);
    let response = client
        .post(format!("{}/api/v1/sessions", harness.rest_url))
        .json(&json!({"prompt": initial}))
        .send()
        .await
        .expect("create real direct session");
    assert!(response.status().is_success());
    let created: serde_json::Value = response.json().await.expect("direct session response");
    assert!(
        created["task_id"].is_null(),
        "direct session has no existing task"
    );
    let session_id = created["session_id"].as_str().expect("direct session id");
    let mut session = harness.session_store.get_session(session_id).await.unwrap().unwrap();
    session.session.status = SessionStatus::Running;
    harness.session_store.update_session(session_id, &session).await.unwrap();
    harness
        .session_store
        .add_session_event(
            session_id,
            SessionEvent::user_input(initial.clone(), "text", None, Some("user".into()), 1),
        )
        .await
        .unwrap();
    let ids = [
        format!("context-a-{}", uuid::Uuid::new_v4()),
        format!("context-b-{}", uuid::Uuid::new_v4()),
    ];
    for id in [&ids[0], &ids[1], &ids[0]] {
        let response = client
            .post(format!(
                "{}/api/v1/sessions/{session_id}/prompt",
                harness.rest_url
            ))
            .json(&json!({"prompt": initial, "operationId": id}))
            .send()
            .await
            .unwrap();
        assert!(response.status().is_success());
        let body: serde_json::Value = response.json().await.unwrap();
        assert_eq!(body["accepted"], true);
        assert_eq!(body["deliveryState"], "delivered");
    }
    let response = client
        .post(format!(
            "{}/api/v1/sessions/{session_id}/prompt",
            harness.rest_url
        ))
        .json(&json!({"prompt": "x".repeat(13_001)}))
        .send()
        .await
        .unwrap();
    assert!(response.status().is_success());
    let refused: serde_json::Value = response.json().await.unwrap();
    assert_eq!(refused["accepted"], false);
    assert_eq!(refused["stopReason"], "context_limit");
    assert_eq!(refused["limitChars"], 16_000);
    assert_eq!(
        refused["currentChars"], 3_000,
        "initial is counted once, two identical delivered turns separately, retry once"
    );
    assert_eq!(refused["usedChars"], 16_001);
    assert_eq!(refused["overLimitBy"], 1);
    assert_eq!(refused["remainingChars"], 13_000);
    assert!(refused.get("operationId").is_none());
    assert_eq!(
        *controller.prompts.lock().unwrap(),
        vec![initial.clone(), initial],
        "cumulative refusal and exact retry must never dispatch extra prompts"
    );
    harness.shutdown();
}

#[async_trait]
impl TaskController for AcceptingController {
    async fn stop_task(&self, _session_id: &str) -> anyhow::Result<()> {
        Ok(())
    }

    async fn structured_prompt_ready(&self, _session_id: &str) -> bool {
        true
    }

    async fn send_prompt(
        &self,
        _session_id: &str,
        message: &str,
    ) -> Result<(), ah_core::structured_prompt::StructuredPromptDeliveryError> {
        self.prompts.lock().expect("prompt recorder lock").push(message.to_string());
        Ok(())
    }
}

async fn read_acp_response(
    socket: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    target_id: i64,
) -> serde_json::Value {
    while let Some(frame) = tokio::time::timeout(std::time::Duration::from_secs(3), socket.next())
        .await
        .expect("ACP response deadline")
    {
        let frame = frame.expect("ACP websocket frame");
        if let WsMessage::Text(text) = frame {
            let value: serde_json::Value = serde_json::from_str(&text).expect("ACP response JSON");
            if value.get("id").and_then(|id| id.as_i64()) == Some(target_id) {
                return value;
            }
        }
    }
    panic!("ACP response with id {target_id} not received");
}

#[cfg(unix)]
async fn read_line_acp_response<R>(lines: &mut Lines<R>, target_id: i64) -> serde_json::Value
where
    R: AsyncBufRead + Unpin,
{
    loop {
        let line = tokio::time::timeout(std::time::Duration::from_secs(3), lines.next_line())
            .await
            .expect("line-framed ACP response deadline")
            .expect("read line-framed ACP response")
            .expect("line-framed ACP connection closed before response");
        let value: serde_json::Value =
            serde_json::from_str(&line).expect("line-framed ACP response JSON");
        if value.get("id").and_then(|id| id.as_i64()) == Some(target_id) {
            return value;
        }
    }
}

/// `POST /sessions/{id}/prompt` to a live session whose launcher registered no
/// structured-prompt consumer is delivered over the PTY that wraps its TUI.
///
/// Delivery is liveness-agnostic (`specs/Session-Lifecycle.md`): the route is
/// chosen by whether the session is running, not by which launcher started it.
/// The terminal transport is fire-and-forget, so `delivered` here means the
/// bytes reached the terminal, not that the agent turned them into a turn.
#[tokio::test]
async fn rest_prompt_delivers_to_a_live_session_over_its_terminal() {
    let mut log = FailureLog::new("session-prompt-delivery", "terminal-only-delivery");
    let controller = Arc::new(TerminalOnlyController::default());
    let harness = RestHarness::start(controller.clone()).await;
    let session_id = harness.create_session().await;
    let mut session = harness
        .session_store
        .get_session(&session_id)
        .await
        .expect("read session")
        .expect("session exists");
    session.session.status = SessionStatus::Running;
    harness
        .session_store
        .update_session(&session_id, &session)
        .await
        .expect("mark session live");
    let operation_id = format!("rest-terminal-{}", uuid::Uuid::new_v4());

    let response = reqwest::Client::new()
        .post(format!(
            "{}/api/v1/sessions/{session_id}/prompt",
            harness.rest_url
        ))
        .json(&serde_json::json!({
            "prompt": "reach me through the terminal",
            "operationId": operation_id
        }))
        .send()
        .await
        .expect("send prompt request");
    let status = response.status();
    let body: serde_json::Value = response.json().await.expect("prompt response JSON");
    let terminal = controller.terminal().await;
    let events = harness
        .session_store
        .get_session_events(&session_id)
        .await
        .expect("read session events");
    let delivered_inputs: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            SessionEvent::UserInput(input) if input.content == b"reach me through the terminal" => {
                Some(input)
            }
            _ => None,
        })
        .collect();
    let delivered_events = delivered_inputs.len();
    log.record(format_args!(
        "session={session_id} status={status} body={body} terminal={terminal:?} \
         delivered_events={delivered_events} events={events:?}"
    ));

    assert_eq!(status, reqwest::StatusCode::OK);
    assert_eq!(
        body.get("accepted").and_then(|value| value.as_bool()),
        Some(true),
        "a live session is reachable through its terminal: {body}"
    );
    assert_eq!(
        body.get("deliveryState").and_then(|value| value.as_str()),
        Some("delivered")
    );
    assert!(
        body.get("stopReason").is_none(),
        "an accepted delivery has no stop reason: {body}"
    );
    assert_eq!(
        body.get("operationId").and_then(|value| value.as_str()),
        Some(operation_id.as_str())
    );
    assert_eq!(
        terminal,
        vec![(
            session_id.clone(),
            "reach me through the terminal".to_string()
        )],
        "the prompt must actually reach the agent terminal exactly once"
    );
    assert_eq!(
        delivered_events, 1,
        "an accepted delivery is recorded exactly once"
    );
    assert_eq!(delivered_inputs[0].input_type, b"text");
    assert_eq!(
        delivered_inputs[0].user_name.as_deref(),
        Some(b"user".as_slice())
    );
    assert_eq!(delivered_inputs[0].user_id, None);
    assert!(
        events.iter().all(|event| !matches!(event, SessionEvent::Log(entry)
        if entry.message == b"user: reach me through the terminal")),
        "delivered human input must not masquerade as assistant Log output"
    );
    harness.shutdown();
}

/// The one shape delivery still refuses: the store reports the session
/// running, but it has neither a structured-prompt consumer nor a recorder
/// connection, so no transport can carry the prompt.
#[tokio::test]
async fn rest_prompt_rejects_live_session_with_no_reachable_transport() {
    let mut log = FailureLog::new("session-prompt-delivery", "unreachable-session-rejection");
    let harness = RestHarness::start(Arc::new(UnreachableSessionController)).await;
    let session_id = harness.create_session().await;
    let mut session = harness
        .session_store
        .get_session(&session_id)
        .await
        .expect("read session")
        .expect("session exists");
    session.session.status = SessionStatus::Running;
    harness
        .session_store
        .update_session(&session_id, &session)
        .await
        .expect("mark session live");
    let operation_id = format!("rest-rejection-{}", uuid::Uuid::new_v4());

    let response = reqwest::Client::new()
        .post(format!(
            "{}/api/v1/sessions/{session_id}/prompt",
            harness.rest_url
        ))
        .json(&serde_json::json!({
            "prompt": "do not falsely accept me",
            "operationId": operation_id
        }))
        .send()
        .await
        .expect("send prompt request");
    let status = response.status();
    let body: serde_json::Value = response.json().await.expect("problem response JSON");
    let events = harness
        .session_store
        .get_session_events(&session_id)
        .await
        .expect("read session events");
    let false_delivery_events = events
        .iter()
        .filter(|event| {
            matches!(
                event,
                SessionEvent::Log(entry)
                    if String::from_utf8_lossy(&entry.message).contains("do not falsely accept me")
            )
        })
        .count();
    log.record(format_args!(
        "session={session_id} status={status} body={body} false_delivery_events={false_delivery_events} events={events:?}"
    ));

    assert_eq!(status, reqwest::StatusCode::OK);
    assert_eq!(
        body.get("accepted").and_then(|value| value.as_bool()),
        Some(false)
    );
    assert_eq!(
        body.get("stopReason").and_then(|value| value.as_str()),
        Some("structured_prompt_unavailable"),
        "rejection must tell callers why the live session cannot consume a structured turn: {body}"
    );
    assert_eq!(
        body.get("operationId").and_then(|value| value.as_str()),
        Some(operation_id.as_str())
    );
    assert_eq!(
        body.get("deliveryState").and_then(|value| value.as_str()),
        Some("rejected")
    );
    assert_eq!(
        false_delivery_events, 0,
        "a rejected prompt must not be recorded as delivered"
    );

    let changed_retry = reqwest::Client::new()
        .post(format!(
            "{}/api/v1/sessions/{session_id}/prompt",
            harness.rest_url
        ))
        .json(&serde_json::json!({
            "prompt": "changed payload must not reuse the stable operation",
            "operationId": operation_id
        }))
        .send()
        .await
        .expect("send conflicting stable retry");
    assert_eq!(
        changed_retry.status(),
        reqwest::StatusCode::CONFLICT,
        "stable operation retries must enforce the complete original payload"
    );

    let whitespace_retry = reqwest::Client::new()
        .post(format!(
            "{}/api/v1/sessions/{session_id}/prompt",
            harness.rest_url
        ))
        .json(&serde_json::json!({
            "prompt": " do not falsely accept me ",
            "operationId": operation_id
        }))
        .send()
        .await
        .expect("send whitespace-distinct stable retry");
    assert_eq!(
        whitespace_retry.status(),
        reqwest::StatusCode::CONFLICT,
        "trimming for transport must not collapse distinct idempotency payloads"
    );

    let attribution_retry = reqwest::Client::new()
        .post(format!(
            "{}/api/v1/sessions/{session_id}/prompt",
            harness.rest_url
        ))
        .json(&serde_json::json!({
            "prompt": "do not falsely accept me",
            "from": {},
            "operationId": operation_id
        }))
        .send()
        .await
        .expect("send attribution-distinct stable retry");
    assert_eq!(
        attribution_retry.status(),
        reqwest::StatusCode::CONFLICT,
        "same prompt text with a changed attribution payload must conflict"
    );

    harness.shutdown();
}

#[tokio::test]
async fn rest_prompt_reports_a_definitive_consumer_rejection() {
    let mut log = FailureLog::new("session-prompt-delivery", "definitive-consumer-rejection");
    let harness = RestHarness::start(Arc::new(RejectingController)).await;
    let session_id = harness.create_session().await;
    let mut session = harness
        .session_store
        .get_session(&session_id)
        .await
        .expect("read session")
        .expect("session exists");
    session.session.status = SessionStatus::Running;
    harness
        .session_store
        .update_session(&session_id, &session)
        .await
        .expect("mark session live");
    let operation_id = format!("consumer-rejection-{}", uuid::Uuid::new_v4());

    let response = reqwest::Client::new()
        .post(format!(
            "{}/api/v1/sessions/{session_id}/prompt",
            harness.rest_url
        ))
        .json(&json!({
            "prompt": "reject this exact turn",
            "operationId": operation_id,
        }))
        .send()
        .await
        .expect("send rejected prompt");
    let status = response.status();
    let body: serde_json::Value = response.json().await.expect("rejection response JSON");
    let events = harness
        .session_store
        .get_session_events(&session_id)
        .await
        .expect("read rejected history");
    let pool = harness
        .session_store
        .session_delivery_pool()
        .expect("database-backed session store");
    let operation = SessionDeliveryStore::new(&pool)
        .get(body["operationId"].as_str().expect("response operation id"))
        .await
        .expect("read rejected operation")
        .expect("rejected operation exists");
    log.record(format_args!(
        "status={status} body={body} operation={operation:?} events={events:?}"
    ));

    assert_eq!(status, reqwest::StatusCode::OK);
    assert_eq!(body["accepted"], false);
    assert_eq!(body["deliveryState"], "rejected");
    assert_eq!(body["stopReason"], "delivery_rejected");
    assert_eq!(operation.state, SessionDeliveryState::Rejected);
    assert!(events.iter().all(|event| !matches!(
        event,
        SessionEvent::Log(entry)
            if String::from_utf8_lossy(&entry.message).contains("reject this exact turn")
    )));
    harness.shutdown();
}

#[tokio::test]
async fn rest_prompt_exact_retry_survives_context_growth_without_redelivery() {
    let mut log = FailureLog::new("session-prompt-delivery", "retry-context-growth");
    let controller = Arc::new(AcceptingController::default());
    let harness = RestHarness::start(controller.clone()).await;
    let session_id = harness.create_session().await;
    let mut session = harness
        .session_store
        .get_session(&session_id)
        .await
        .expect("read session")
        .expect("session exists");
    session.session.status = SessionStatus::Running;
    harness
        .session_store
        .update_session(&session_id, &session)
        .await
        .expect("mark session live");
    let operation_id = format!("context-stable-retry-{}", uuid::Uuid::new_v4());
    let prompt = "x".repeat(8_000);
    let url = format!("{}/api/v1/sessions/{session_id}/prompt", harness.rest_url);

    let first = reqwest::Client::new()
        .post(&url)
        .json(&json!({"prompt": prompt, "operationId": operation_id}))
        .send()
        .await
        .expect("send first stable prompt");
    let first_status = first.status();
    let first_body: serde_json::Value = first.json().await.expect("first response JSON");
    let retry = reqwest::Client::new()
        .post(&url)
        .json(&json!({"prompt": prompt, "operationId": operation_id}))
        .send()
        .await
        .expect("retry stable prompt after history growth");
    let retry_status = retry.status();
    let retry_body: serde_json::Value = retry.json().await.expect("retry response JSON");
    let delivered = controller.prompts.lock().expect("prompt recorder lock").len();
    log.record(format_args!(
        "first_status={first_status} first_body={first_body} retry_status={retry_status} \
         retry_body={retry_body} delivered={delivered}"
    ));

    assert_eq!(first_status, reqwest::StatusCode::OK);
    assert_eq!(retry_status, reqwest::StatusCode::OK);
    assert_eq!(first_body["deliveryState"], "delivered");
    assert_eq!(retry_body["deliveryState"], "delivered");
    assert_eq!(retry_body["accepted"], true);
    assert_eq!(delivered, 1, "an exact retry must not repeat transport");
    harness.shutdown();
}

#[tokio::test]
async fn operation_id_in_another_session_cannot_bypass_context_admission() {
    let mut log = FailureLog::new("session-prompt-delivery", "retry-session-scope");
    let controller = Arc::new(AcceptingController::default());
    let harness = RestHarness::start(controller.clone()).await;
    let first_session = harness.create_session().await;
    let second_session = harness.create_session().await;
    for session_id in [&first_session, &second_session] {
        let mut session = harness
            .session_store
            .get_session(session_id)
            .await
            .expect("read session")
            .expect("session exists");
        session.session.status = SessionStatus::Running;
        harness
            .session_store
            .update_session(session_id, &session)
            .await
            .expect("mark session live");
    }
    let operation_id = format!("session-scoped-retry-{}", uuid::Uuid::new_v4());
    let first = reqwest::Client::new()
        .post(format!(
            "{}/api/v1/sessions/{first_session}/prompt",
            harness.rest_url
        ))
        .json(&json!({"prompt": "first session payload", "operationId": operation_id}))
        .send()
        .await
        .expect("create first session operation");
    assert_eq!(first.status(), reqwest::StatusCode::OK);

    let second = reqwest::Client::new()
        .post(format!(
            "{}/api/v1/sessions/{second_session}/prompt",
            harness.rest_url
        ))
        .json(&json!({
            "prompt": "x".repeat(20_000),
            "operationId": operation_id,
        }))
        .send()
        .await
        .expect("send oversized prompt with another session's operation id");
    let second_status = second.status();
    let second_body: serde_json::Value = second.json().await.expect("context response JSON");
    let delivered = controller.prompts.lock().expect("prompt recorder lock").len();
    log.record(format_args!(
        "first_session={first_session} second_session={second_session} \
         second_status={second_status} second_body={second_body} delivered={delivered}"
    ));

    assert_eq!(second_status, reqwest::StatusCode::OK);
    assert_eq!(second_body["accepted"], false);
    assert_eq!(second_body["stopReason"], "context_limit");
    assert!(second_body.get("operationId").is_none());
    assert_eq!(
        delivered, 1,
        "another session's operation must neither bypass admission nor reach transport"
    );
    harness.shutdown();
}

#[tokio::test]
async fn rest_prompt_retry_reports_an_existing_claim_without_masking_payload_conflicts() {
    let mut log = FailureLog::new("session-prompt-delivery", "claimed-retry-truth");
    let harness = RestHarness::start(Arc::new(UnreachableSessionController)).await;
    let session_id = harness.create_session().await;
    let mut session = harness
        .session_store
        .get_session(&session_id)
        .await
        .expect("read session")
        .expect("session exists");
    session.session.status = SessionStatus::Running;
    harness
        .session_store
        .update_session(&session_id, &session)
        .await
        .expect("mark session live");
    let pool = harness
        .session_store
        .session_delivery_pool()
        .expect("database-backed session store");
    let operation_id = format!("claimed-retry-{}", uuid::Uuid::new_v4());
    let prompt = "the original caller still owns this exact prompt";
    let store = SessionDeliveryStore::new(&pool);
    store
        .enqueue(&NewSessionDelivery {
            operation_id: operation_id.clone(),
            session_id: session_id.clone(),
            org_id: TenantContext::default().org_id().as_str().to_string(),
            message: prompt.to_string(),
            idempotency_key: serde_json::to_string(&json!({
                "version": 1,
                "prompt": prompt,
                "from": null,
            }))
            .expect("serialize prompt identity"),
            events: Vec::new(),
            completion: SessionDeliveryCompletion::Direct,
        })
        .await
        .expect("seed stable delivery operation");
    assert!(matches!(
        store.claim(&operation_id, "rest-delivery-live-owner", 30).await,
        Ok(SessionDeliveryClaim::Send(_))
    ));

    let retry = reqwest::Client::new()
        .post(format!(
            "{}/api/v1/sessions/{session_id}/prompt",
            harness.rest_url
        ))
        .json(&json!({"prompt": prompt, "operationId": operation_id}))
        .send()
        .await
        .expect("send exact stable retry");
    let retry_status = retry.status();
    let retry_body: serde_json::Value = retry.json().await.expect("retry response JSON");
    let conflicting = reqwest::Client::new()
        .post(format!(
            "{}/api/v1/sessions/{session_id}/prompt",
            harness.rest_url
        ))
        .json(&json!({
            "prompt": "different input must not borrow the existing claim",
            "operationId": operation_id
        }))
        .send()
        .await
        .expect("send conflicting stable retry");
    let operation = store
        .get(&operation_id)
        .await
        .expect("read claimed operation")
        .expect("claimed operation exists");
    log.record(format_args!(
        "retry_status={retry_status} retry_body={retry_body} \
         conflict_status={} operation={operation:?}",
        conflicting.status()
    ));

    assert_eq!(retry_status, reqwest::StatusCode::OK);
    assert_eq!(
        retry_body.get("accepted").and_then(serde_json::Value::as_bool),
        Some(true),
        "the exact durable reservation remains accepted: {retry_body}"
    );
    assert_eq!(
        retry_body.get("deliveryState").and_then(serde_json::Value::as_str),
        Some("claimed")
    );
    assert_eq!(
        conflicting.status(),
        reqwest::StatusCode::CONFLICT,
        "a different payload must not inherit the accepted claim"
    );
    assert_eq!(operation.state, SessionDeliveryState::Claimed);
    harness.shutdown();
}

#[tokio::test]
async fn rest_feedback_rejection_keeps_response_and_history_pending_atomically() {
    let mut log = FailureLog::new("session-prompt-delivery", "feedback-rejection-atomicity");
    let harness = RestHarness::start(Arc::new(UnreachableSessionController)).await;
    let session_id = harness.create_session().await;
    let mut session = harness
        .session_store
        .get_session(&session_id)
        .await
        .expect("read session")
        .expect("session exists");
    session.session.status = SessionStatus::Running;
    harness
        .session_store
        .update_session(&session_id, &session)
        .await
        .expect("mark session live");
    let pool = harness
        .session_store
        .session_delivery_pool()
        .expect("database-backed session store");
    let tenant = TenantContext::default();
    let task_id = format!("feedback-delivery-task-{}", uuid::Uuid::new_v4());
    TaskStore::new(&pool, &tenant)
        .create(&CreateTaskParams {
            id: Some(TaskId(task_id.clone())),
            prompt: "atomic REST feedback delivery".to_string(),
            workspace_path: None,
            created_by_user_id: None,
        })
        .await
        .expect("create feedback task");
    sqlx::query("UPDATE sessions SET task_id = ? WHERE id = ?")
        .bind(&task_id)
        .bind(&session_id)
        .execute(&pool)
        .await
        .expect("bind session to feedback task");
    let feedback = FeedbackRequestStore::new(&pool, &tenant)
        .create(&CreateFeedbackRequestParams {
            questions: None,
            task_id: task_id.clone(),
            feedback_type: FeedbackType::Question,
            question: "Should delivery remain atomic?".to_string(),
            options: None,
            attachments: None,
            context: None,
            session_id: Some(session_id.clone()),
            content_dir: None,
            timeout: None,
            expires_at: None,
            origin: None,
        })
        .await
        .expect("create feedback request");
    let history_before = harness
        .session_store
        .get_session_events(&session_id)
        .await
        .expect("read history before response");

    let response = reqwest::Client::new()
        .post(format!(
            "{}/api/v1/tasks/{task_id}/feedback/{}/respond",
            harness.rest_url, feedback.id.0
        ))
        .json(&json!({
            "response": {"text": "yes"},
            "comment": "only after acknowledgement"
        }))
        .send()
        .await
        .expect("send feedback response");
    let status = response.status();
    let body: serde_json::Value = response.json().await.expect("problem response JSON");
    let pending = FeedbackRequestStore::new(&pool, &tenant)
        .get(feedback.id)
        .await
        .expect("read rejected feedback")
        .expect("feedback remains present");
    let history_after = harness
        .session_store
        .get_session_events(&session_id)
        .await
        .expect("read history after response");
    let operation_id = pending
        .delivery_operation_id
        .as_deref()
        .expect("feedback exposes its durable operation");
    let operation = SessionDeliveryStore::new(&pool)
        .get(operation_id)
        .await
        .expect("read delivery operation")
        .expect("delivery operation exists");
    log.record(format_args!(
        "status={status} body={body} pending={pending:?} operation={operation:?} \
         history_before={history_before:?} history_after={history_after:?}"
    ));

    assert_eq!(status, reqwest::StatusCode::CONFLICT);
    assert_eq!(pending.status, FeedbackStatus::Pending);
    assert!(pending.response.is_none());
    assert!(pending.response_comment.is_none());
    assert_eq!(operation.state, SessionDeliveryState::Rejected);
    assert_eq!(history_after, history_before);
    harness.shutdown();
}

#[tokio::test]
async fn concurrent_exact_feedback_response_reports_the_in_flight_operation() {
    let mut log = FailureLog::new("session-prompt-delivery", "feedback-in-flight-retry");
    let controller = Arc::new(BlockingController::default());
    let harness = RestHarness::start(controller.clone()).await;
    let session_id = harness.create_session().await;
    let mut session = harness
        .session_store
        .get_session(&session_id)
        .await
        .expect("read session")
        .expect("session exists");
    session.session.status = SessionStatus::Running;
    harness
        .session_store
        .update_session(&session_id, &session)
        .await
        .expect("mark session live");
    let pool = harness
        .session_store
        .session_delivery_pool()
        .expect("database-backed session store");
    let tenant = TenantContext::default();
    let task_id = format!("feedback-concurrent-task-{}", uuid::Uuid::new_v4());
    TaskStore::new(&pool, &tenant)
        .create(&CreateTaskParams {
            id: Some(TaskId(task_id.clone())),
            prompt: "concurrent feedback response".to_string(),
            workspace_path: None,
            created_by_user_id: None,
        })
        .await
        .expect("create feedback task");
    sqlx::query("UPDATE sessions SET task_id = ? WHERE id = ?")
        .bind(&task_id)
        .bind(&session_id)
        .execute(&pool)
        .await
        .expect("bind session to feedback task");
    let feedback = FeedbackRequestStore::new(&pool, &tenant)
        .create(&CreateFeedbackRequestParams {
            questions: None,
            task_id: task_id.clone(),
            feedback_type: FeedbackType::Question,
            question: "Can exact responders share a claim?".to_string(),
            options: None,
            attachments: None,
            context: None,
            session_id: Some(session_id.clone()),
            content_dir: None,
            timeout: None,
            expires_at: None,
            origin: None,
        })
        .await
        .expect("create feedback request");
    let endpoint = format!(
        "{}/api/v1/tasks/{task_id}/feedback/{}/respond",
        harness.rest_url, feedback.id.0
    );
    let payload = json!({
        "response": {"text": "yes"},
        "comment": "exact concurrent response",
    });
    let first_endpoint = endpoint.clone();
    let first_payload = payload.clone();
    let first = tokio::spawn(async move {
        reqwest::Client::new().post(first_endpoint).json(&first_payload).send().await
    });
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        controller.entered.notified(),
    )
    .await
    .expect("first response did not reach transport");

    let concurrent = reqwest::Client::new()
        .post(&endpoint)
        .json(&payload)
        .send()
        .await
        .expect("send concurrent exact response");
    let concurrent_status = concurrent.status();
    let concurrent_body: serde_json::Value =
        concurrent.json().await.expect("concurrent response JSON");
    log.record(format_args!(
        "concurrent_status={concurrent_status} concurrent_body={concurrent_body}"
    ));
    assert_eq!(concurrent_status, reqwest::StatusCode::OK);
    assert_eq!(concurrent_body["status"], "pending");
    assert_eq!(concurrent_body["delivery_operation_state"], "in_flight");

    controller.release.notify_one();
    let completed = first.await.expect("first response task").expect("first response request");
    let completed_status = completed.status();
    let completed_body: serde_json::Value =
        completed.json().await.expect("completed response JSON");
    let answered = FeedbackRequestStore::new(&pool, &tenant)
        .get(feedback.id)
        .await
        .expect("read answered feedback")
        .expect("feedback remains present");
    log.record(format_args!(
        "completed_status={completed_status} completed_body={completed_body} answered={answered:?} calls={}",
        controller.calls.load(Ordering::SeqCst)
    ));
    assert_eq!(completed_status, reqwest::StatusCode::OK);
    assert_eq!(completed_body["status"], "answered");
    assert_eq!(answered.status, FeedbackStatus::Answered);
    assert_eq!(controller.calls.load(Ordering::SeqCst), 1);
    harness.shutdown();
}

/// Complete REST coverage for evidence-backed `delivered` reconciliation.
///
/// @tag complete-rest
/// @tag rest
/// @tag security
#[tokio::test]
async fn rest_reconciliation_finalizes_without_transport_and_records_audit() {
    let mut log = FailureLog::new("session-prompt-delivery", "reconciliation-finalize-audit");
    verify_complete_rest_reconciliation_linkage()
        .expect("Complete REST reconciliation scenarios must remain linked");
    let controller = Arc::new(AcceptingController::default());
    let harness = RestHarness::start(controller.clone()).await;
    let session_id = harness.create_session().await;
    let other_session_id = harness.create_session().await;
    let operation_id = format!("uncertain-operation-{}", uuid::Uuid::new_v4());
    let evidence = "consumer incident log confirms the stable operation id";
    let client = reqwest::Client::new();
    let pool = harness
        .session_store
        .session_delivery_pool()
        .expect("database-backed session store");
    let tenant = TenantContext::default();
    let event = SessionEvent::log(
        SessionLogLevel::Info,
        "reconciled durable prompt".to_string(),
        None,
        chrono::Utc::now().timestamp_millis() as u64,
    );
    let store = SessionDeliveryStore::new(&pool);
    store
        .enqueue(&NewSessionDelivery {
            operation_id: operation_id.clone(),
            session_id: session_id.clone(),
            org_id: tenant.org_id().as_str().to_string(),
            message: "reconciled durable prompt".to_string(),
            idempotency_key: "direct:reconciled durable prompt".to_string(),
            events: vec![SessionDeliveryEvent {
                kind: "log".to_string(),
                payload: serde_json::to_string(&event).expect("serialize delivery event"),
            }],
            completion: SessionDeliveryCompletion::Direct,
        })
        .await
        .expect("enqueue reconciliation fixture");
    let initial_claim = store.claim(&operation_id, "crashed-worker", 30).await;
    if !matches!(initial_claim, Ok(SessionDeliveryClaim::Send(_))) {
        log.record(format_args!("unexpected initial claim: {initial_claim:?}"));
        panic!("reconciliation fixture was not claimable");
    }
    store
        .mark_in_flight(&operation_id, "crashed-worker")
        .await
        .expect("mark reconciliation fixture in flight");
    sqlx::query("UPDATE session_delivery_operations SET claim_deadline = ? WHERE operation_id = ?")
        .bind("1970-01-01T00:00:00Z")
        .bind(&operation_id)
        .execute(&pool)
        .await
        .expect("expire in-flight lease");
    store.recover_stale_claims().await.expect("quarantine uncertain fixture");

    let cross_session = client
        .post(format!(
            "{}/api/v1/sessions/{other_session_id}/delivery-operations/{operation_id}/reconcile",
            harness.rest_url
        ))
        .json(&json!({
            "outcome": "delivered",
            "evidence": evidence
        }))
        .send()
        .await
        .expect("send cross-session reconciliation request");
    let cross_session_status = cross_session.status();
    let cross_session_body: serde_json::Value =
        cross_session.json().await.expect("cross-session reconciliation problem JSON");
    let after_cross_session = store
        .get(&operation_id)
        .await
        .expect("load operation after cross-session reconciliation")
        .expect("operation remains after cross-session reconciliation");
    log.record(format_args!(
        "cross_session_status={cross_session_status} cross_session_body={cross_session_body} \
         after_cross_session={after_cross_session:?}"
    ));
    assert_eq!(cross_session_status, reqwest::StatusCode::NOT_FOUND);
    assert_eq!(cross_session_body["title"], "Not Found");
    assert_eq!(cross_session_body["status"], 404);
    assert!(
        cross_session_body["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains("operation not found")),
        "cross-session denial must not disclose another session's operation: {cross_session_body}"
    );
    assert_eq!(
        after_cross_session.state,
        SessionDeliveryState::Uncertain,
        "a session path must not authorize reconciliation of another session's operation"
    );

    let invalid = client
        .post(format!(
            "{}/api/v1/sessions/{session_id}/delivery-operations/{operation_id}/reconcile",
            harness.rest_url
        ))
        .json(&json!({
            "outcome": "delivered",
            "evidence": "   "
        }))
        .send()
        .await
        .expect("send invalid reconciliation request");
    let invalid_status = invalid.status();
    let invalid_body: serde_json::Value =
        invalid.json().await.expect("invalid reconciliation problem JSON");
    let after_invalid = store
        .get(&operation_id)
        .await
        .expect("load operation after invalid reconciliation")
        .expect("operation remains after invalid reconciliation");
    log.record(format_args!(
        "invalid_status={invalid_status} invalid_body={invalid_body} after_invalid={after_invalid:?}"
    ));
    assert_eq!(invalid_status, reqwest::StatusCode::BAD_REQUEST);
    assert_eq!(invalid_body["title"], "Bad Request");
    assert_eq!(invalid_body["status"], 400);
    assert!(
        invalid_body["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains("evidence")),
        "validation response must identify the invalid evidence: {invalid_body}"
    );
    assert_eq!(
        after_invalid.state,
        SessionDeliveryState::Uncertain,
        "invalid evidence must not resolve the durable ambiguity"
    );

    let response = client
        .post(format!(
            "{}/api/v1/sessions/{session_id}/delivery-operations/{operation_id}/reconcile",
            harness.rest_url
        ))
        .json(&json!({
            "outcome": "delivered",
            "evidence": evidence
        }))
        .send()
        .await
        .expect("send reconciliation request");
    let status = response.status();
    let body: serde_json::Value = response.json().await.expect("reconciliation response JSON");
    let operation = store
        .get(&operation_id)
        .await
        .expect("load reconciled operation")
        .expect("reconciled operation exists");
    let events = harness
        .session_store
        .get_session_events(&session_id)
        .await
        .expect("read reconciled history");
    let audit_rows =
        sqlx::query("SELECT details FROM audit_events WHERE session_id = ? AND path = ?")
            .bind(&session_id)
            .bind(format!("session-delivery:{operation_id}"))
            .fetch_all(&pool)
            .await
            .expect("load reconciliation audit records");
    let audit_details: serde_json::Value = serde_json::from_str(
        audit_rows
            .first()
            .expect("reconciliation audit record")
            .try_get::<String, _>("details")
            .expect("decode reconciliation audit details")
            .as_str(),
    )
    .expect("parse reconciliation audit details");
    log.record(format_args!(
        "status={status} body={body} operation={operation:?} events={events:?} \
         audit_details={audit_details} transport_prompts={:?}",
        controller.prompts.lock().expect("prompt recorder lock")
    ));

    assert_eq!(status, reqwest::StatusCode::OK);
    assert_eq!(body["sessionId"], session_id);
    assert_eq!(body["operationId"], operation_id);
    assert_eq!(body["state"], "delivered");
    assert_eq!(body["outcome"], "delivered");
    assert_eq!(body["finalized"], true);
    assert_eq!(operation.state, SessionDeliveryState::Delivered);
    assert_eq!(
        operation.reconciliation_outcome.as_deref(),
        Some("delivered")
    );
    assert_eq!(operation.last_error.as_deref(), Some(evidence));
    assert!(operation.projection_completed_at.is_some());
    assert_eq!(
        events.iter().filter(|candidate| **candidate == event).count(),
        1,
        "reconciliation must finalize durable history exactly once"
    );
    assert_eq!(
        audit_rows.len(),
        1,
        "operator reconciliation must be audited once"
    );
    assert_eq!(audit_details["action"], "session_delivery_reconcile");
    assert_eq!(audit_details["actor"], tenant.org_id().as_str());
    assert_eq!(audit_details["operation_id"], operation_id);
    assert_eq!(audit_details["session_id"], session_id);
    assert_eq!(audit_details["org_id"], tenant.org_id().as_str());
    assert_eq!(audit_details["outcome"], "delivered");
    assert_eq!(audit_details["evidence"], evidence);
    assert!(
        controller.prompts.lock().expect("prompt recorder lock").is_empty(),
        "delivered reconciliation must finalize durable state without repeating transport"
    );

    let replay = client
        .post(format!(
            "{}/api/v1/sessions/{session_id}/delivery-operations/{operation_id}/reconcile",
            harness.rest_url
        ))
        .json(&json!({
            "outcome": "delivered",
            "evidence": evidence
        }))
        .send()
        .await
        .expect("replay reconciliation request");
    let replay_status = replay.status();
    let replay_body: serde_json::Value =
        replay.json().await.expect("reconciliation conflict problem JSON");
    let events_after_replay = harness
        .session_store
        .get_session_events(&session_id)
        .await
        .expect("read history after reconciliation replay");
    let audit_count_after_replay: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM audit_events WHERE session_id = ? AND path = ?")
            .bind(&session_id)
            .bind(format!("session-delivery:{operation_id}"))
            .fetch_one(&pool)
            .await
            .expect("count audit records after reconciliation replay");
    log.record(format_args!(
        "replay_status={replay_status} replay_body={replay_body} \
         events_after_replay={events_after_replay:?} \
         audit_count_after_replay={audit_count_after_replay}"
    ));
    assert_eq!(replay_status, reqwest::StatusCode::CONFLICT);
    assert_eq!(replay_body["title"], "Conflict");
    assert_eq!(replay_body["status"], 409);
    assert!(
        replay_body["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains("not uncertain")),
        "replay conflict must explain the state precondition: {replay_body}"
    );
    assert_eq!(
        events_after_replay.iter().filter(|candidate| **candidate == event).count(),
        1,
        "a reconciliation replay must not duplicate durable history"
    );
    assert_eq!(
        audit_count_after_replay, 1,
        "a rejected reconciliation replay must not create another accepted audit record"
    );
    harness.shutdown();
}

/// Complete REST coverage for evidence-backed `not_delivered` reconciliation.
///
/// @tag complete-rest
/// @tag rest
#[tokio::test]
async fn not_delivered_reconciliation_revokes_stale_launcher_replay_state() {
    let mut log = FailureLog::new("session-prompt-delivery", "reconciliation-revokes-launcher");
    verify_complete_rest_reconciliation_linkage()
        .expect("Complete REST reconciliation scenarios must remain linked");
    let controller = Arc::new(ReconciliationController::default());
    let harness = RestHarness::start(controller.clone()).await;
    let session_id = harness.create_session().await;
    let mut session = harness
        .session_store
        .get_session(&session_id)
        .await
        .expect("load retry session")
        .expect("retry session exists");
    session.session.status = SessionStatus::Running;
    harness
        .session_store
        .update_session(&session_id, &session)
        .await
        .expect("mark retry session running");
    let operation_id = format!("not-delivered-operation-{}", uuid::Uuid::new_v4());
    let evidence = "consumer transcript has no matching operation";
    let message = "retry only after evidence";
    let idempotency_key = serde_json::to_string(&json!({
        "version": 1,
        "prompt": message,
        "from": null
    }))
    .expect("serialize production prompt identity");
    let client = reqwest::Client::new();
    let pool = harness
        .session_store
        .session_delivery_pool()
        .expect("database-backed session store");
    let tenant = TenantContext::default();
    let store = SessionDeliveryStore::new(&pool);
    store
        .enqueue(&NewSessionDelivery {
            operation_id: operation_id.clone(),
            session_id: session_id.clone(),
            org_id: tenant.org_id().as_str().to_string(),
            message: message.to_string(),
            idempotency_key,
            events: Vec::new(),
            completion: SessionDeliveryCompletion::Direct,
        })
        .await
        .expect("enqueue not-delivered reconciliation fixture");
    assert!(matches!(
        store.claim(&operation_id, "ambiguous-worker", 30).await,
        Ok(SessionDeliveryClaim::Send(_))
    ));
    store
        .mark_in_flight(&operation_id, "ambiguous-worker")
        .await
        .expect("mark reconciliation fixture in flight");
    store
        .mark_uncertain(
            &operation_id,
            "ambiguous-worker",
            "consumer outcome could not be observed",
        )
        .await
        .expect("quarantine reconciliation fixture");

    let response = client
        .post(format!(
            "{}/api/v1/sessions/{session_id}/delivery-operations/{operation_id}/reconcile",
            harness.rest_url
        ))
        .json(&json!({
            "outcome": "not_delivered",
            "evidence": evidence
        }))
        .send()
        .await
        .expect("send not-delivered reconciliation request");
    let status = response.status();
    let body: serde_json::Value = response.json().await.expect("reconciliation response JSON");
    let operation = store
        .get(&operation_id)
        .await
        .expect("load reconciled operation")
        .expect("reconciled operation exists");
    let audit_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM audit_events WHERE session_id = ? AND path = ?")
            .bind(&session_id)
            .bind(format!("session-delivery:{operation_id}"))
            .fetch_one(&pool)
            .await
            .expect("count not-delivered reconciliation audit records");
    let revocations = controller.revocations.load(Ordering::SeqCst);
    let prompts_after_reconciliation =
        controller.prompts.lock().expect("prompt recorder lock").clone();
    log.record(format_args!(
        "status={status} body={body} operation={operation:?} \
         audit_count={audit_count} revocations={revocations} \
         prompts_after_reconciliation={prompts_after_reconciliation:?}"
    ));

    assert_eq!(status, reqwest::StatusCode::OK);
    assert_eq!(body["sessionId"], session_id);
    assert_eq!(body["operationId"], operation_id);
    assert_eq!(body["state"], "reconciled");
    assert_eq!(body["outcome"], "not_delivered");
    assert_eq!(body["finalized"], false);
    assert_eq!(operation.state, SessionDeliveryState::Reconciled);
    assert_eq!(
        operation.reconciliation_outcome.as_deref(),
        Some("not_delivered")
    );
    assert_eq!(operation.last_error.as_deref(), Some(evidence));
    assert_eq!(
        audit_count, 1,
        "not-delivered reconciliation must be audited"
    );
    assert_eq!(
        revocations, 1,
        "not-delivered evidence must revoke the launcher's stale replay cache before retry"
    );
    assert!(
        prompts_after_reconciliation.is_empty(),
        "reconciliation itself must not repeat transport"
    );

    let retry = client
        .post(format!(
            "{}/api/v1/sessions/{session_id}/prompt",
            harness.rest_url
        ))
        .json(&json!({
            "prompt": message,
            "operationId": operation_id
        }))
        .send()
        .await
        .expect("send exact stable-id retry");
    let retry_status = retry.status();
    let retry_body: serde_json::Value = retry.json().await.expect("stable-id retry response JSON");
    let retried_operation = store
        .get(&operation_id)
        .await
        .expect("load stable-id retry operation")
        .expect("stable-id retry operation exists");
    let retry_prompts = controller.prompts.lock().expect("prompt recorder lock").clone();
    log.record(format_args!(
        "retry_status={retry_status} retry_body={retry_body} \
         retried_operation={retried_operation:?} retry_prompts={retry_prompts:?}"
    ));
    assert_eq!(retry_status, reqwest::StatusCode::OK);
    assert_eq!(retry_body["sessionId"], session_id);
    assert_eq!(retry_body["operationId"], operation_id);
    assert_eq!(retry_body["accepted"], true);
    assert_eq!(retry_body["deliveryState"], "delivered");
    assert_eq!(retried_operation.state, SessionDeliveryState::Delivered);
    assert_eq!(retried_operation.reconciliation_outcome, None);
    assert_eq!(retry_prompts, vec![message.to_string()]);
    assert_eq!(
        controller.revocations.load(Ordering::SeqCst),
        1,
        "the exact retry must use the one reconciliation revocation"
    );
    harness.shutdown();
}

#[tokio::test]
async fn websocket_acp_prompt_preserves_structured_capability_rejection() {
    let mut log = FailureLog::new("session-prompt-delivery", "acp-websocket-rejection");
    let (acp_url, handle, session_store) =
        common::acp::spawn_acp_server_with_controller(Arc::new(UnreachableSessionController)).await;
    let (mut socket, _) =
        tokio_tungstenite::connect_async(common::acp::acp_request_with_api_key(&acp_url))
            .await
            .expect("connect ACP websocket");

    socket
        .send(WsMessage::Text(
            json!({"id":1,"method":"initialize","params":{"protocolVersion":"1.0"}}).to_string(),
        ))
        .await
        .expect("initialize ACP connection");
    let initialized = read_acp_response(&mut socket, 1).await;
    socket
        .send(WsMessage::Text(
            json!({
                "id": 2,
                "method": "session/new",
                "params": {"prompt": "initial", "agent": "sonnet"}
            })
            .to_string(),
        ))
        .await
        .expect("create ACP session");
    let created = read_acp_response(&mut socket, 2).await;
    let session_id = created
        .pointer("/result/sessionId")
        .and_then(|value| value.as_str())
        .expect("created session id")
        .to_string();
    let mut session = session_store
        .get_session(&session_id)
        .await
        .expect("read ACP session")
        .expect("ACP session exists");
    session.session.status = SessionStatus::Running;
    session_store
        .update_session(&session_id, &session)
        .await
        .expect("mark ACP session running");
    socket
        .send(WsMessage::Text(
            json!({
                "id": 3,
                "method": "session/prompt",
                "params": {"sessionId": session_id, "message": "must reject"}
            })
            .to_string(),
        ))
        .await
        .expect("send ACP prompt");
    let rejected = read_acp_response(&mut socket, 3).await;
    let events = session_store
        .get_session_events(&session_id)
        .await
        .expect("read ACP session history");
    let false_delivery_events = events
        .iter()
        .filter(|event| {
            matches!(
                event,
                SessionEvent::Log(entry)
                    if String::from_utf8_lossy(&entry.message).contains("must reject")
            )
        })
        .count();
    log.record(format_args!(
        "initialized={initialized} created={created} rejected={rejected} false_delivery_events={false_delivery_events} events={events:?}"
    ));

    assert_eq!(
        rejected.pointer("/result/accepted").and_then(|value| value.as_bool()),
        Some(false)
    );
    assert_eq!(
        rejected.pointer("/result/stopReason").and_then(|value| value.as_str()),
        Some("structured_prompt_unavailable")
    );
    assert_eq!(
        false_delivery_events, 0,
        "ACP rejection must not create false durable history"
    );
    handle.abort();
    let _ = handle.await;
}

/// The UDS transport executes the same newline-delimited dispatcher as ACP
/// stdio. Exercise that production route independently of the WebSocket path.
#[cfg(unix)]
#[tokio::test]
async fn uds_stdio_route_preserves_structured_capability_rejection() {
    let mut log = FailureLog::new("session-prompt-delivery", "acp-uds-stdio-rejection");
    let socket_dir = tempfile::tempdir().expect("ACP UDS directory");
    let socket_path = socket_dir.path().join("acp.sock");
    let configured_path = socket_path.clone();
    let (_acp_url, handle, session_store) = common::acp::spawn_acp_server_with_controller_config(
        Arc::new(UnreachableSessionController),
        |config| config.acp.uds_path = Some(configured_path),
    )
    .await;

    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while !socket_path.exists() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("ACP UDS listener readiness");

    let stream = ah_ipc::connect(&socket_path).await.expect("connect ACP UDS");
    let (reader, mut writer) = tokio::io::split(stream);
    let mut lines = BufReader::new(reader).lines();
    for request in [
        json!({"id":1,"method":"initialize","params":{"protocolVersion":"1.0"}}),
        json!({"id":2,"method":"authenticate","params":{"apiKey":"secret"}}),
        json!({
            "id":3,
            "method":"session/new",
            "params":{"prompt":"initial", "agent":"sonnet"}
        }),
    ] {
        writer
            .write_all(format!("{request}\n").as_bytes())
            .await
            .expect("write ACP UDS request");
        let response_id = request["id"].as_i64().expect("request id");
        let response = read_line_acp_response(&mut lines, response_id).await;
        log.record(format_args!("response[{response_id}]={response}"));
        if response_id == 3 {
            let session_id = response
                .pointer("/result/sessionId")
                .and_then(|value| value.as_str())
                .expect("created UDS ACP session id")
                .to_string();
            let mut session = session_store
                .get_session(&session_id)
                .await
                .expect("read UDS ACP session")
                .expect("UDS ACP session exists");
            session.session.status = SessionStatus::Running;
            session_store
                .update_session(&session_id, &session)
                .await
                .expect("mark UDS ACP session running");

            writer
                .write_all(
                    format!(
                        "{}\n",
                        json!({
                            "id":4,
                            "method":"session/prompt",
                            "params":{"sessionId":session_id, "message":"must reject on stdio route"}
                        })
                    )
                    .as_bytes(),
                )
                .await
                .expect("write UDS ACP prompt");
            let rejected = read_line_acp_response(&mut lines, 4).await;
            let events = session_store
                .get_session_events(&session_id)
                .await
                .expect("read UDS ACP history");
            let false_delivery_events = events
                .iter()
                .filter(|event| {
                    matches!(
                        event,
                        SessionEvent::Log(entry)
                            if String::from_utf8_lossy(&entry.message)
                                .contains("must reject on stdio route")
                    )
                })
                .count();
            log.record(format_args!(
                "rejected={rejected} false_delivery_events={false_delivery_events} events={events:?}"
            ));
            assert_eq!(
                rejected.pointer("/result/accepted").and_then(|value| value.as_bool()),
                Some(false)
            );
            assert_eq!(
                rejected.pointer("/result/stopReason").and_then(|value| value.as_str()),
                Some("structured_prompt_unavailable")
            );
            assert_eq!(false_delivery_events, 0);
        }
    }

    handle.abort();
    let _ = handle.await;
}
