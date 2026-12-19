// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros.
#![allow(clippy::disallowed_methods)]

//! A Manager has every feedback route, as any session token has, and sends a
//! reframed question's `reframes` itself (FM-AREQ55, approved 2026-11-27 by
//! ZK (ah-manager-questions q2); simplified 2026-12-02 by ZK: "Manager sends
//! reframes, full feedback routes"; `specs/Manager-Agent.md` § The consent
//! boundary and § A sub-agent's question; `specs/REST-Service/API.md`
//! § Feedback, `reframes`).
//!
//! - `reframes` is the caller's: the server checks only that the inbox item it
//!   names is an item of the caller's organization (`400` otherwise) and
//!   stores it as sent.
//! - A Manager's request is raised as its own session: the server sets
//!   `sessionId` to the Manager session the credential names and refuses
//!   (`403`) one that names another session. Other callers are unchanged.
//!
//! The items are real: a worker parks on a question as an agent does, and the
//! hub's `GET /inbox` lists it. The hub is the in-process multi-tenant hub of
//! `manager_consent_routes.rs`.

mod common;
#[path = "common/manager_hub.rs"]
mod manager_hub;

use std::time::Duration;

use ah_local_db::{TenantContext, TenantId};
use ah_rest_server::ServerConfig;
use ah_rest_server::manager_consent::{MANAGER_TOKEN_REFUSAL, mint_manager_jwt_with};
use manager_hub::{
    DUE, Findings, Hub, HubSpec, JWT_SECRET, Shape, bearer, manager_choice, run_large,
};
use reqwest::Method;
use serde_json::{Value, json};

const ORG_A: &str = "11111111-1111-4111-8111-111111111111";
const ORG_B: &str = "22222222-2222-4222-8222-222222222222";

fn config() -> ServerConfig {
    ServerConfig {
        jwt_secret: Some(JWT_SECRET.to_string()),
        ..ServerConfig::default()
    }
}

fn manager_token(manager_session: &str) -> String {
    mint_manager_jwt_with(
        &config(),
        &format!("installer-of-{ORG_A}"),
        &TenantContext::new(TenantId::new(ORG_A).expect("a tenant id")),
        manager_session,
        Duration::from_secs(600),
    )
    .expect("mint the Manager's credential")
}

async fn manager_session(hub: &Hub) -> String {
    hub.start_conversation(ORG_A, "a question for the Manager").await;
    let sessions = hub.manager_sessions_within(ORG_A, 1, DUE).await;
    sessions.first().expect("a Manager session")["id"]
        .as_str()
        .expect("an id")
        .to_string()
}

/// An ordinary worker task of `org`: (task id, session id).
async fn worker_of(hub: &Hub, org: &str) -> (String, String) {
    let choice = manager_choice();
    let request = json!({
        "prompt": "an ordinary worker",
        "repo": { "mode": "none" },
        "runtime": { "type": "local" },
        "output": { "format": "text", "flavor": "native" },
        "agents": [{
            "agent": { "software": choice.agent },
            "model": choice.model.clone().unwrap_or_default(),
        }],
    });
    let (status, body) = hub.post(org, "/tasks", &request).await;
    assert!(
        (200..300).contains(&status),
        "the worker task of {org} was refused ({status}): {body}"
    );
    (
        body["task_id"].as_str().expect("a task id").to_string(),
        body["session_ids"][0].as_str().expect("a session id").to_string(),
    )
}

/// Park `session` on a question as an agent does, so the real inbox lists it.
async fn park(hub: &Hub, session: &str) {
    use ah_rest_api_contract::{SessionAgentQuestionKind, SessionEvent};
    use ah_rest_server::models::SessionStore as _;
    let store = &hub.harness.as_ref().expect("an in-process hub").session_store;
    let now = chrono::Utc::now().timestamp_millis() as u64;
    for event in [
        SessionEvent::agent_question(
            "q-1",
            SessionAgentQuestionKind::FreeForm,
            "Where does the retry budget apply?",
            &[],
            now,
        ),
        SessionEvent::session_awaiting_input("q-1", now),
    ] {
        store.add_session_event(session, event).await.expect("park the session");
    }
}

/// The id of `session`'s item in the real inbox, read as `token`.
async fn inbox_item_of(hub: &Hub, token: &str, session: &str) -> String {
    let (status, body) = send(hub, token, &Method::GET, "/inbox", &Value::Null).await;
    assert!(
        (200..300).contains(&status),
        "read the inbox: {status} {body}"
    );
    body["items"]
        .as_array()
        .and_then(|items| items.iter().find(|item| item["session"]["id"] == session))
        .and_then(|item| item["id"].as_str())
        .unwrap_or_else(|| panic!("no item of {session} in the inbox: {body}"))
        .to_string()
}

/// A parked worker of `org` and its inbox item, read as `token` (a token of
/// `org`): (task id, session id, item id).
async fn parked_worker(hub: &Hub, org: &str, token: &str) -> (String, String, String) {
    let (task, session) = worker_of(hub, org).await;
    park(hub, &session).await;
    let item = inbox_item_of(hub, token, &session).await;
    (task, session, item)
}

/// Send `method path` with the Bearer `token` and, unless it is a GET or a
/// DELETE, `body` (JSON, or the raw bytes of a string for a content upload).
async fn send(hub: &Hub, token: &str, method: &Method, path: &str, body: &Value) -> (u16, Value) {
    let mut request = hub
        .client
        .request(method.clone(), hub.url(path))
        .bearer_auth(token)
        .timeout(Duration::from_secs(8));
    if *method != Method::GET && *method != Method::DELETE {
        request = match body {
            Value::String(raw) => request.body(raw.clone()),
            _ => request.json(body),
        };
    }
    let Ok(response) = request.send().await else {
        return (0, json!("no answer within 8s"));
    };
    let status = response.status().as_u16();
    let text = response.text().await.unwrap_or_default();
    (
        status,
        serde_json::from_str(&text).unwrap_or(Value::String(text)),
    )
}

fn ok(status: u16) -> bool {
    (200..300).contains(&status)
}

fn refused_by_the_rule(status: u16, body: &Value) -> bool {
    status == 403 && body.to_string().contains(MANAGER_TOKEN_REFUSAL)
}

fn reframed_question() -> Value {
    json!({
        "type": "options",
        "question": "Where does the retry budget apply? (the spec leaves it open)",
        "options": [
            { "id": "per-run", "label": "Per run" },
            { "id": "per-task", "label": "Per task" },
        ],
    })
}

/// A reframed question whose `reframes` is `reframes`.
fn reframing(reframes: Value) -> Value {
    let mut question = reframed_question();
    question["reframes"] = reframes;
    question
}

/// A Manager's request with `reframes` naming an existing item of its
/// organization is created, and the `reframes` it sent is what the create
/// answers and what a read returns, with and without `requestId` (an ended
/// turn's item may name no request). Any other caller may send `reframes`
/// too, and it is stored as sent.
///
/// Mutation: stop storing `reframes` (`store.create` for every request) and
/// the round-trip checks go red; drop `requestId` or fill it in when absent
/// and the "as sent" checks go red; refuse a non-Manager's `reframes` and the
/// installer's check goes red.
#[test]
fn a_manager_sends_reframes_and_reads_it_back_as_sent() {
    run_large("manager-feedback-reframes-round-trip", || async {
        let hub = Hub::start(HubSpec::new(Shape::MultiTenant)).await;
        let manager = manager_session(&hub).await;
        let token = manager_token(&manager);
        let installer = bearer(ORG_A);
        let (task, session, item) = parked_worker(&hub, ORG_A, &token).await;
        let mut f = Findings::default();
        let create = format!("/tasks/{task}/feedback");

        for (who, caller, reframes) in [
            (
                "the Manager, with requestId",
                &token,
                json!({ "inboxItemId": item, "sessionId": session, "requestId": "q-1" }),
            ),
            (
                "the Manager, without requestId",
                &token,
                json!({ "inboxItemId": item, "sessionId": session }),
            ),
            (
                "the installer",
                &installer,
                json!({ "inboxItemId": item, "sessionId": session, "requestId": "q-1" }),
            ),
        ] {
            let mut request = reframing(reframes.clone());
            if std::ptr::eq(caller, &installer) {
                // Every feedback request names the session that asks it
                // (`specs/Agent-Feedback.md` § Create the request); a
                // Manager's token names its own session, the installer's does
                // not, so the installer's request names the task's session.
                request["sessionId"] = json!(session);
            }
            let (status, body) = send(&hub, caller, &Method::POST, &create, &request).await;
            f.check(ok(status), || {
                format!("{who}: POST {create}: {status}: {body}")
            });
            f.check(body["reframes"] == reframes, || {
                format!(
                    "{who}: the create answers reframes {}, not {reframes}",
                    body["reframes"]
                )
            });
            let Some(id) = body["id"].as_str() else {
                continue;
            };
            let read = format!("/tasks/{task}/feedback/{id}");
            let (status, body) = send(&hub, caller, &Method::GET, &read, &Value::Null).await;
            f.check(ok(status), || {
                format!("{who}: GET {read}: {status}: {body}")
            });
            f.check(body["reframes"] == reframes, || {
                format!(
                    "{who}: the stored reframes is {}, not {reframes}",
                    body["reframes"]
                )
            });
        }

        let (status, body) = send(&hub, &token, &Method::POST, &create, &reframed_question()).await;
        f.check(ok(status) && body.get("reframes").is_none(), || {
            format!("a request without reframes: {status}, carries {body}")
        });
        f.finish();
    });
}

/// `reframes` must name an item of the caller's organization's inbox: an id
/// no item has (a malformed one, or one of a real session at another
/// instant), and another organization's real item, are refused `400`, for the
/// Manager and for any other caller.
///
/// Mutation: drop the existence check in `create_task_feedback` and every
/// check goes red; check the item in every organization (or with the
/// unscoped inbox) and the other-organization check goes red.
#[test]
fn reframes_naming_no_item_of_the_organization_is_refused() {
    run_large("manager-feedback-reframes-exists", || async {
        let hub = Hub::start(HubSpec::new(Shape::MultiTenant)).await;
        let manager = manager_session(&hub).await;
        let token = manager_token(&manager);
        let installer = bearer(ORG_A);
        let (task, session, _) = parked_worker(&hub, ORG_A, &token).await;
        let (_, their_session, their_item) = parked_worker(&hub, ORG_B, &bearer(ORG_B)).await;
        let mut f = Findings::default();
        let create = format!("/tasks/{task}/feedback");

        for (what, reframes) in [
            (
                "a malformed item id",
                json!({ "inboxItemId": "no-such-item", "sessionId": session }),
            ),
            (
                "an item of a real session at another instant",
                json!({ "inboxItemId": format!("{session}@1"), "sessionId": session }),
            ),
            (
                "another organization's item",
                json!({ "inboxItemId": their_item, "sessionId": their_session }),
            ),
        ] {
            for (who, caller) in [("the Manager", &token), ("the installer", &installer)] {
                let (status, body) = send(
                    &hub,
                    caller,
                    &Method::POST,
                    &create,
                    &reframing(reframes.clone()),
                )
                .await;
                f.check(status == 400, || {
                    format!("{who}, reframes naming {what}: {status}, not 400: {body}")
                });
            }
        }
        f.finish();
    });
}

/// A Manager's request is raised as its own session: with `sessionId`
/// omitted or naming the Manager session it is created with the Manager's
/// `sessionId`; naming any other session it is refused `403` (not by the
/// allowlist rule). The installer's request keeps the `sessionId` it sent.
///
/// Mutation: drop the `sessionId` override in
/// `guarded::create_feedback_for_task` and the "omitted" check goes red;
/// drop the other-session refusal in `manager_feedback_session` and the
/// `403` check goes red; apply the override to every caller and the
/// installer's check goes red.
#[test]
fn a_managers_request_is_raised_as_its_own_session() {
    run_large("manager-feedback-own-session", || async {
        let hub = Hub::start(HubSpec::new(Shape::MultiTenant)).await;
        let manager = manager_session(&hub).await;
        let token = manager_token(&manager);
        let installer = bearer(ORG_A);
        let (task, session, item) = parked_worker(&hub, ORG_A, &token).await;
        let mut f = Findings::default();
        let create = format!("/tasks/{task}/feedback");
        let reframes = json!({ "inboxItemId": item, "sessionId": session });

        for (what, session_id) in [("omitted", None), ("its own", Some(manager.as_str()))] {
            let mut request = reframing(reframes.clone());
            if let Some(session_id) = session_id {
                request["sessionId"] = json!(session_id);
            }
            let (status, body) = send(&hub, &token, &Method::POST, &create, &request).await;
            f.check(ok(status), || format!("sessionId {what}: {status}: {body}"));
            let Some(id) = body["id"].as_str() else {
                continue;
            };
            let read = format!("/tasks/{task}/feedback/{id}");
            let (_, body) = send(&hub, &token, &Method::GET, &read, &Value::Null).await;
            f.check(body["sessionId"] == manager.as_str(), || {
                format!("sessionId {what}: the request is not the Manager's own wait: {body}")
            });
        }

        let mut as_the_worker = reframing(reframes.clone());
        as_the_worker["sessionId"] = json!(session);
        let (status, body) = send(&hub, &token, &Method::POST, &create, &as_the_worker).await;
        f.check(status == 403 && !refused_by_the_rule(status, &body), || {
            format!("a Manager's request raised as the worker's session: {status}, not 403: {body}")
        });

        let (status, body) = send(&hub, &installer, &Method::POST, &create, &as_the_worker).await;
        f.check(ok(status), || {
            format!("the installer's request: {status}: {body}")
        });
        if let Some(id) = body["id"].as_str() {
            let read = format!("/tasks/{task}/feedback/{id}");
            let (_, body) = send(&hub, &installer, &Method::GET, &read, &Value::Null).await;
            f.check(body["sessionId"] == session.as_str(), || {
                format!("the installer's request is not raised as the session it named: {body}")
            });
        }
        f.finish();
    });
}

/// A Manager token has every feedback route, as any session token has:
/// create, list, read, record an exploration, the content routes (upload,
/// list, read, delete) and withdraw. Routes outside the feedback routes that
/// were refused stay refused by the rule (stop, delete, the terminal).
///
/// Mutation: drop any one feedback allowlist entry and its check goes red;
/// widen the allowlist to `/tasks/:id/stop`, `DELETE /tasks/:id` or the
/// terminal and the "still refused" checks go red.
#[test]
fn a_manager_token_has_every_feedback_route() {
    run_large("manager-feedback-every-route", || async {
        let hub = Hub::start(HubSpec::new(Shape::MultiTenant)).await;
        let manager = manager_session(&hub).await;
        let token = manager_token(&manager);
        let (task, session) = worker_of(&hub, ORG_A).await;
        let mut f = Findings::default();
        let base = format!("/tasks/{task}/feedback");

        let (status, body) = send(&hub, &token, &Method::POST, &base, &reframed_question()).await;
        assert!(
            ok(status),
            "the Manager creates a request: {status}: {body}"
        );
        let id = body["id"].as_str().expect("an id").to_string();
        let request = format!("{base}/{id}");

        let (status, body) = send(&hub, &token, &Method::GET, &base, &Value::Null).await;
        f.check(ok(status) && body.to_string().contains(&id), || {
            format!("GET {base} (list): {status}: {body}")
        });
        let (status, body) = send(&hub, &token, &Method::GET, &request, &Value::Null).await;
        f.check(ok(status), || {
            format!("GET {request} (read): {status}: {body}")
        });

        let exploration = json!({
            "maxConcurrent": 1,
            "answers": [{ "answer": "per-run", "state": "queued" }],
        });
        let path = format!("{request}/exploration");
        let (status, body) = send(&hub, &token, &Method::PUT, &path, &exploration).await;
        f.check(ok(status), || {
            format!("PUT {path} (exploration): {status}: {body}")
        });

        // The content routes: whatever the content store answers (a hub with
        // no persistent data directory may not store server-side content),
        // it is not a refusal.
        let page = json!("<!doctype html><p>Options and their implications</p>");
        let none = Value::Null;
        for (method, path, body) in [
            (Method::PUT, format!("{request}/content/index.html"), &page),
            (Method::GET, format!("{request}/content"), &none),
            (Method::GET, format!("{request}/content/"), &none),
            (Method::GET, format!("{request}/content/index.html"), &none),
            (
                Method::DELETE,
                format!("{request}/content/index.html"),
                &none,
            ),
        ] {
            let (status, answer) = send(&hub, &token, &method, &path, body).await;
            println!("{method} {path}: {status}: {answer}");
            f.check(status != 403, || {
                format!("{method} {path} (content) was refused: {answer}")
            });
        }

        let (status, body) = send(&hub, &token, &Method::DELETE, &request, &Value::Null).await;
        f.check(ok(status), || {
            format!("DELETE {request} (withdraw): {status}: {body}")
        });

        for (method, path) in [
            (Method::POST, format!("/tasks/{task}/stop")),
            (Method::DELETE, format!("/tasks/{task}")),
            (Method::POST, format!("/sessions/{session}/stop")),
            (Method::GET, format!("/sessions/{session}/terminal")),
        ] {
            let (status, body) = send(&hub, &token, &method, &path, &json!({})).await;
            f.check(refused_by_the_rule(status, &body), || {
                format!("Manager token {method} {path}: {status}, not the rule's 403: {body}")
            });
        }
        f.finish();
    });
}

/// A token whose Manager claim names a session of the tenant that is not a
/// Manager session (a worker's) creates no feedback request: `403`, not the
/// allowlist rule's refusal, with and without a `sessionId` naming that
/// worker. The claim is the server's, but only a real Manager session's
/// request is raised as its own wait.
///
/// Mutation: skip `verify_manager_session` in `manager_feedback_session` and
/// both checks go red (the request is created as the worker's session).
#[test]
fn a_claim_naming_a_non_manager_session_creates_no_feedback_request() {
    run_large("manager-feedback-non-manager-claim", || async {
        let hub = Hub::start(HubSpec::new(Shape::MultiTenant)).await;
        let _manager = manager_session(&hub).await;
        let (task, worker) = worker_of(&hub, ORG_A).await;
        let token = manager_token(&worker);
        let mut f = Findings::default();
        let create = format!("/tasks/{task}/feedback");

        let mut as_the_worker = reframed_question();
        as_the_worker["sessionId"] = json!(worker);
        for (what, request) in [
            ("sessionId omitted", reframed_question()),
            ("sessionId naming the worker", as_the_worker),
        ] {
            let (status, body) = send(&hub, &token, &Method::POST, &create, &request).await;
            f.check(status == 403 && !refused_by_the_rule(status, &body), || {
                format!("a worker-session claim, {what}: {status}, not 403: {body}")
            });
        }
        f.finish();
    });
}
