// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Remote-Mode M2: OSS-edition user attribution end-to-end.
//!
//! Verifies that a user-question (feedback) response submitted with the
//! cooperative `X-User-Id` header on a single-user OSS server is attributed to
//! that user — the middleware resolves `AuthenticatedTenantPrincipal.user_id`
//! and the `respond_to_feedback` handler persists it as
//! `feedback_requests.responder_user_id` (the `user_questions.responder_user_id`
//! attribution join key described in `specs/Remote-Mode.md` §3.1).

use std::fs::{File, metadata};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;

use ah_local_db::{
    CreateTaskParams, FeedbackRequestId, FeedbackRequestStore, TaskId, TaskStore, TenantContext,
};
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use reqwest::StatusCode;
use serde_json::json;
use uuid::Uuid;

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let mut path = std::env::temp_dir();
        path.push(format!("ah-rest-oss-attr-{name}-{}.log", Uuid::new_v4()));
        let file = File::create(&path).expect("create log file");
        Self { path, file }
    }

    fn record(&mut self, msg: impl AsRef<str>) {
        writeln!(self.file, "{}", msg.as_ref()).expect("write log line");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let mut stderr = std::io::stderr().lock();
            let _ = writeln!(stderr, "test log: {} ({} bytes)", self.path.display(), size);
        }
    }
}

/// A user-question response carrying `X-User-Id` records the responder's
/// resolved user id in the durable feedback row.
#[tokio::test]
async fn test_oss_question_response_attributes_responder_user_id() {
    let mut log = TestLog::new("responder-attribution");

    // The harness runs in single-user (SQLite) mode by default, which is the
    // OSS-edition deployment where cooperative X-User-Id attribution applies.
    let harness = RestHarness::start(Arc::new(TestTaskController::new())).await;
    let http = reqwest::Client::new();

    let task_id = "task-oss-attr";

    // Seed the owning task directly (feedback_requests has a FK to tasks). This
    // keeps the test focused on attribution rather than the task-creation path.
    let tenant = TenantContext::default();
    TaskStore::for_database(harness.db.as_ref(), &tenant)
        .create(&CreateTaskParams {
            id: Some(TaskId(task_id.to_string())),
            prompt: "seed task for attribution test".to_string(),
            workspace_path: None,
            created_by_user_id: None,
        })
        .await
        .expect("seed task");
    // `create_task` records the channel a task arrived on, and feedback
    // requests are refused for a task without one; record it here as the
    // REST task-creation path would.
    TaskStore::for_database(harness.db.as_ref(), &tenant)
        .set_origin(
            &TaskId(task_id.to_string()),
            &json!({ "channel": "rest_api" }),
        )
        .await
        .expect("record task origin");

    // Create a task-scoped (session-less) user question. A session-less feedback
    // request takes the durable `store.respond` path, which is the branch that
    // persists `responder_user_id` directly.
    let create = http
        .post(format!(
            "{}/api/v1/tasks/{task_id}/feedback",
            harness.rest_url
        ))
        .json(&json!({
            "type": "custom_form",
            "question": "Approve the deployment?",
            "context": { "source": "oss-attribution-test" },
        }))
        .send()
        .await
        .expect("create feedback request");
    let status = create.status();
    let body: serde_json::Value = create.json().await.expect("feedback create json");
    log.record(format!("create status={status} body={body}"));
    assert_eq!(status, StatusCode::OK, "create feedback body={body}");
    let feedback_id = body["id"].as_str().expect("feedback id").to_string();

    // Respond WITH the cooperative attribution header.
    let respond = http
        .post(format!(
            "{}/api/v1/tasks/{task_id}/feedback/{feedback_id}/respond",
            harness.rest_url
        ))
        .header("X-User-Id", "carol")
        .json(&json!({ "response": { "answer": "yes" }, "comment": "looks good" }))
        .send()
        .await
        .expect("respond to feedback");
    let respond_status = respond.status();
    let respond_body: serde_json::Value = respond.json().await.expect("respond json");
    log.record(format!(
        "respond status={respond_status} body={respond_body}"
    ));
    assert_eq!(
        respond_status,
        StatusCode::OK,
        "respond body={respond_body}"
    );
    assert_eq!(
        respond_body["status"], "answered",
        "respond body={respond_body}"
    );

    // The durable feedback row must record the attributed responder. This is the
    // production attribution wiring: the tenant middleware resolved the
    // principal's user_id from X-User-Id, and the handler stamped it here.
    let fid = FeedbackRequestId(feedback_id.parse::<i64>().expect("numeric feedback id"));
    let store = FeedbackRequestStore::for_database(harness.db.as_ref(), &tenant);
    let record = store.get(fid).await.expect("load feedback").expect("feedback exists");
    log.record(format!(
        "stored responder_user_id={:?}",
        record.responder_user_id
    ));
    assert_eq!(
        record.responder_user_id.as_deref(),
        Some("carol"),
        "the responder's resolved user_id must be persisted on the feedback row"
    );

    harness.shutdown();
}
