// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros.
#![allow(clippy::disallowed_methods)]

//! A token that carries the Manager claim is deny-by-default (FM23 step 1b;
//! proposed by the driver and told to fm-mgr, NOT operator-approved: B38 is
//! "A now, C later" and this is the interim, Manager-only application of C,
//! keyed on the signed `ah_manager_session` claim).
//!
//! The Manager's token is owner-wide in its tenant, so the consent guards on
//! the seven session-acting routes are not enough: every other route that acts
//! on a session (terminal, stop, delete, shares, decisions) would take it.
//! `POST /sessions/:id/messages` is allowed to any session of the tenant with
//! no consent check (approved 2026-11-28 by operator, relayed by fm-mgr): a
//! briefing is a message the receiving session may ignore (B33). So a request
//! authenticated by a Manager-claim token is allowed only on
//! `manager_token_may_call`'s explicit allowlist and answers `403` otherwise. A token without the claim (the installer's own) is untouched.
//!
//! The hub is the in-process multi-tenant hub of `manager_consent_routes.rs`.

mod common;
#[path = "common/manager_hub.rs"]
mod manager_hub;

use std::time::Duration;

use ah_local_db::{TenantContext, TenantId};
use ah_rest_api_contract::cross_agent_messaging::{CrossAgentRequest, RecipientDescriptor};
use ah_rest_server::ServerConfig;
use ah_rest_server::manager_consent::{
    MANAGER_TOKEN_ALLOWLIST, MANAGER_TOKEN_REFUSAL, manager_token_may_call, mint_manager_jwt_with,
};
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

/// An ordinary worker task of the tenant: (task id, session id).
async fn worker(hub: &Hub) -> (String, String) {
    worker_of(hub, ORG_A).await
}

/// An ordinary worker task of `org`, with no `manager` block (it consents to
/// nothing): (task id, session id).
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

async fn send(hub: &Hub, token: &str, method: &Method, path: &str, body: &Value) -> (u16, String) {
    let mut request = hub
        .client
        .request(method.clone(), hub.url(path))
        .bearer_auth(token)
        .timeout(Duration::from_secs(8));
    if *method != Method::GET {
        request = request.json(body);
    }
    // A handler that holds the connection open (a stream) reached its handler.
    let Ok(response) = request.send().await else {
        return (0, "no answer within 8s".to_string());
    };
    let status = response.status().as_u16();
    (status, response.text().await.unwrap_or_default())
}

fn refused_by_the_rule(status: u16, body: &str) -> bool {
    status == 403 && body.contains(MANAGER_TOKEN_REFUSAL)
}

/// Every route that acts on a session without the consent check, as the
/// reviewer listed them, with real patterns; `{s}` is the target session,
/// `{t}` its task.
fn bypass_routes() -> Vec<(Method, &'static str)> {
    let post = Method::POST;
    vec![
        (Method::GET, "/sessions/{s}/terminal"),
        (Method::GET, "/sessions/{s}/pty"),
        (post.clone(), "/sessions/{s}/suggestions/approve-batch"),
        (post.clone(), "/sessions/{s}/suggestions/sg-1/approve"),
        (post.clone(), "/sessions/{s}/stop"),
        (post.clone(), "/sessions/{s}/pause"),
        (post.clone(), "/sessions/{s}/resume"),
        (post.clone(), "/sessions/{s}/branch"),
        (post.clone(), "/sessions/{s}/switch-os"),
        (post.clone(), "/sessions/{s}/model"),
        (post.clone(), "/sessions/{s}/continuations"),
        (post.clone(), "/sessions/{s}/shares"),
        (Method::GET, "/sessions/{s}/shares"),
        (Method::DELETE, "/sessions/{s}/shares/g-1"),
        (Method::DELETE, "/sessions/{s}/participants/p-1"),
        (Method::PATCH, "/sessions/{s}/participants/p-1"),
        (Method::PATCH, "/sessions/{s}"),
        (Method::DELETE, "/sessions/{s}"),
        (
            post.clone(),
            "/sessions/{s}/endpoint-approvals/r-1/decision",
        ),
        (post.clone(), "/approval-requests/ar-1/decision"),
        (post.clone(), "/areqs/k-1/approve"),
        (post.clone(), "/areqs/k-1/reject"),
        (post.clone(), "/conversation-dispatches/d-1/approve"),
        (post.clone(), "/conversation-dispatches/d-1/reject"),
        (post.clone(), "/proposals/p-1/approve"),
        (post.clone(), "/tasks/{t}/stop"),
        (Method::DELETE, "/tasks/{t}"),
    ]
}

fn fill(path: &str, session: &str, task: &str) -> String {
    path.replace("{s}", session).replace("{t}", task)
}

/// A Manager token is refused on every session-acting route outside the
/// allowlist; the installer's ordinary token reaches the handler on the same
/// table (whatever the handler answers, it is not this rule's refusal).
///
/// Mutation: allow everything and this goes red; add `/sessions/:id/terminal`
/// (or `/stop`) to the allowlist and this goes red; apply the rule to every
/// token and the installer half goes red. `/messages` is not in the table: it
/// is allowed (see `a_manager_token_may_brief_any_session_by_message`).
#[test]
fn a_manager_token_is_refused_on_every_session_acting_route_outside_the_allowlist() {
    run_large("manager-scope-refused", || async {
        let hub = Hub::start(HubSpec::new(Shape::MultiTenant)).await;
        let manager = manager_session(&hub).await;
        let manager_token = manager_token(&manager);
        let (task, session) = worker(&hub).await;
        let mut f = Findings::default();
        for (method, template) in bypass_routes() {
            let path = fill(template, &session, &task);
            let (status, body) = send(&hub, &manager_token, &method, &path, &json!({})).await;
            f.check(refused_by_the_rule(status, &body), || {
                format!("Manager token {method} {template}: {status}, not the rule's 403: {body}")
            });
        }
        let installer = bearer(ORG_A);
        // One more worker for the installer: the table stops and deletes it
        // part-way, and the later routes then answer 404 or 409, which is
        // still "not this rule's refusal".
        let (task, session) = worker(&hub).await;
        for (method, template) in bypass_routes() {
            let path = fill(template, &session, &task);
            let (status, body) = send(&hub, &installer, &method, &path, &json!({})).await;
            f.check(!refused_by_the_rule(status, &body), || {
                format!(
                    "the installer's {method} {template} was refused by the Manager rule: {body}"
                )
            });
        }
        f.finish();
    });
}

/// A Manager token may brief ANY session of its tenant by message, with no
/// consent check (approved 2026-11-28 by operator, relayed by fm-mgr; B33: a
/// briefing is a message the receiving session may ignore). The target here
/// consents to nothing (no `manager` block). Both bodies the route takes reach
/// the handler and are accepted: the inbound shape posted to the worker's own
/// path, and the cross-agent shape `ah agent command message` sends, posted to
/// the Manager's own session naming the worker as recipient. Another tenant's
/// session answers 404 (the handler's tenant check), not the rule's 403. The
/// other refusals stay: stop, terminal and an AREQ decision are still the
/// rule's 403.
///
/// Mutation: drop the `/messages` allowlist entry and this goes red.
#[test]
fn a_manager_token_may_brief_any_session_by_message() {
    run_large("manager-scope-messages", || async {
        let hub = Hub::start(HubSpec::new(Shape::MultiTenant)).await;
        let manager = manager_session(&hub).await;
        let token = manager_token(&manager);
        let (task, session) = worker(&hub).await;
        let (_, theirs) = worker_of(&hub, ORG_B).await;
        let mut f = Findings::default();

        let briefing = json!({ "from": "manager", "message": "a briefing from the Manager" });
        let path = format!("/sessions/{session}/messages");
        let (status, body) = send(&hub, &token, &Method::POST, &path, &briefing).await;
        f.check(!refused_by_the_rule(status, &body), || {
            format!("POST {path} was refused by the Manager rule: {body}")
        });
        f.check(!body.contains("consent"), || {
            format!("POST {path} was refused for consent: {status}: {body}")
        });
        f.check((200..300).contains(&status), || {
            format!("POST {path} (inbound shape) was not accepted: {status}: {body}")
        });

        // The body `ah agent command message id:<worker>` builds.
        let cross_agent = serde_json::to_value(CrossAgentRequest::new(
            manager.clone(),
            RecipientDescriptor::ById {
                id: session.clone(),
            },
            "a briefing from the Manager",
        ))
        .expect("serialize the cross-agent request");
        let path = format!("/sessions/{manager}/messages");
        let (status, body) = send(&hub, &token, &Method::POST, &path, &cross_agent).await;
        f.check(!refused_by_the_rule(status, &body), || {
            format!("POST {path} (cross-agent shape) was refused by the Manager rule: {body}")
        });
        f.check((200..300).contains(&status), || {
            format!("POST {path} (cross-agent shape) was not accepted: {status}: {body}")
        });

        let path = format!("/sessions/{theirs}/messages");
        let (status, body) = send(&hub, &token, &Method::POST, &path, &briefing).await;
        f.check(status == 404, || {
            format!("POST {path} on another tenant's session is {status}, not 404: {body}")
        });

        for (method, path) in [
            (Method::POST, format!("/sessions/{session}/stop")),
            (Method::GET, format!("/sessions/{session}/terminal")),
            (Method::POST, format!("/tasks/{task}/stop")),
            (Method::POST, "/areqs/k-1/approve".to_string()),
            (Method::POST, "/approval-requests/ar-1/decision".to_string()),
        ] {
            let (status, body) = send(&hub, &token, &method, &path, &json!({})).await;
            f.check(refused_by_the_rule(status, &body), || {
                format!("Manager token {method} {path}: {status}, not the rule's 403: {body}")
            });
        }
        f.check(
            may(
                Method::POST,
                &format!("/api/v1/sessions/{session}/messages"),
            ),
            || "the pure rule does not allow POST /sessions/:id/messages".to_string(),
        );
        f.finish();
    });
}

/// What the ordinary CLI needs still works with the Manager's token: listing
/// and reading sessions, creating a task, reading its own conversations.
///
/// Mutation: deny everything and this goes red.
#[test]
fn a_manager_token_can_use_what_the_ordinary_cli_needs() {
    run_large("manager-scope-allowed", || async {
        let hub = Hub::start(HubSpec::new(Shape::MultiTenant)).await;
        let manager = manager_session(&hub).await;
        let token = manager_token(&manager);
        let (task, session) = worker(&hub).await;
        let mut f = Findings::default();
        let reads = [
            "/sessions".to_string(),
            format!("/sessions/{session}"),
            format!("/sessions/{session}/info"),
            "/tasks".to_string(),
            format!("/tasks/{task}"),
            "/inbox".to_string(),
            "/executors".to_string(),
            "/manager/conversations".to_string(),
        ];
        for path in &reads {
            let (status, body) = send(&hub, &token, &Method::GET, path, &json!({})).await;
            f.check(!refused_by_the_rule(status, &body), || {
                format!("GET {path} was refused by the Manager rule: {body}")
            });
            f.check((200..300).contains(&status), || {
                format!("GET {path}: {status}: {body}")
            });
        }
        // Creating a task, as `ah task create` does.
        let choice = manager_choice();
        let request = json!({
            "prompt": "a task the Manager creates",
            "repo": { "mode": "none" },
            "runtime": { "type": "local" },
            "output": { "format": "text", "flavor": "native" },
            "agents": [{
                "agent": { "software": choice.agent },
                "model": choice.model.clone().unwrap_or_default(),
            }],
        });
        let (status, body) = send(&hub, &token, &Method::POST, "/tasks", &request).await;
        f.check((200..300).contains(&status), || {
            format!("POST /tasks with the Manager token: {status}: {body}")
        });
        // Its own conversation: a turn on a new conversation.
        let (status, body) = send(
            &hub,
            &token,
            &Method::POST,
            "/manager/conversations",
            &json!({ "message": "hello" }),
        )
        .await;
        f.check(!refused_by_the_rule(status, &body), || {
            format!("POST /manager/conversations was refused by the Manager rule: {body}")
        });
        f.finish();
    });
}

/// Routes that return secrets or credentials stay refused to the Manager
/// token, and reach their handler for the installer.
///
/// Mutation: allow every GET and this goes red.
#[test]
fn secret_bearing_reads_are_refused_for_the_manager_token() {
    run_large("manager-scope-secrets", || async {
        let hub = Hub::start(HubSpec::new(Shape::MultiTenant)).await;
        let manager = manager_session(&hub).await;
        let token = manager_token(&manager);
        let installer = bearer(ORG_A);
        let mut f = Findings::default();
        for path in [
            "/credentials",
            "/credentials/c-1",
            "/credentials/c-1/browser-session",
            "/credentials/c-1/2fa",
            "/llm-proxy/tokens",
            "/llm-proxy/registration",
            "/vault/objects",
            "/vault/objects/o-1",
            "/vault/enrollments",
            "/extensions/x/credential-status",
            "/login-requests/l-1/enrollment",
            "/auth/step-up",
            "/workspaces/w-1/configuration",
        ] {
            let (status, body) = send(&hub, &token, &Method::GET, path, &json!({})).await;
            f.check(refused_by_the_rule(status, &body), || {
                format!("Manager token GET {path}: {status}, not the rule's 403: {body}")
            });
            let (status, body) = send(&hub, &installer, &Method::GET, path, &json!({})).await;
            f.check(!refused_by_the_rule(status, &body), || {
                format!("the installer's GET {path} was refused by the Manager rule: {body}")
            });
        }
        f.finish();
    });
}

// -- d: pure-function tests (no hub) -------------------------------------

fn may(method: Method, path: &str) -> bool {
    manager_token_may_call(&method, path)
}

/// A route that is not on the allowlist is denied, whatever it is: unknown
/// paths, new routes, other prefixes, odd spellings.
///
/// Mutation: default the function to true and this goes red.
#[test]
fn a_route_added_to_the_router_is_denied_until_allowlisted() {
    for (method, path) in [
        (Method::GET, "/api/v1/brand-new-route"),
        (Method::POST, "/api/v1/brand-new-route"),
        (Method::DELETE, "/api/v1/sessions/s-1"),
        (Method::GET, "/api/v1/sessions/s-1/terminal"),
        (Method::GET, "/api/v1/sessions/s-1/pty"),
        (Method::POST, "/api/v1/sessions/s-1/stop"),
        (Method::GET, "/api/v1/sessions/s-1/messages"),
        (Method::PUT, "/api/v1/sessions/s-1/messages"),
        (Method::POST, "/api/v1/sessions/s-1/messages/m-1"),
        (Method::POST, "/api/v1/sessions//messages"),
        (Method::GET, "/api/v1/credentials"),
        (Method::GET, "/healthz"),
        (Method::GET, "/api/v1"),
        (Method::GET, "/api/v1/"),
        (Method::GET, "/api/v1/sessions/"),
        (Method::GET, "/api/v1//sessions"),
        (Method::GET, "/api/v1/sessions//info"),
        (Method::GET, "/api/v1/sessions/s-1/info/extra"),
        (Method::OPTIONS, "/api/v1/sessions"),
        (Method::PUT, "/api/v1/tasks"),
        (Method::POST, "/api/v1/sessions/s-1"),
        (Method::GET, "/api/v1/sessions/s-1/files/content/etc/passwd"),
    ] {
        assert!(
            !may(method.clone(), path),
            "{method} {path} must be denied by default"
        );
    }
}

/// The allowlist is pinned: a change to it is deliberate and shows here.
/// FM23 step 3a (`ah inbox answer` and `ah inbox approve`) added no entry: they
/// use the session question-answer and permission routes listed here. No
/// approval-request decision route is on it (the operator decides those).
/// `POST /sessions/:id/messages` is on it with no consent check (approved
/// 2026-11-28 by operator, relayed by fm-mgr; B33: a briefing may be ignored).
/// Every feedback route, `/tasks/:id/feedback…`, is on it, as any session
/// token has it (FM-AREQ55, approved 2026-11-27 by ZK (ah-manager-questions
/// q2), the full routes 2026-12-02 by ZK; `tests/manager_feedback_requests.rs`).
#[test]
fn the_allowlist_is_exactly_the_documented_set() {
    let mut got: Vec<String> = MANAGER_TOKEN_ALLOWLIST
        .iter()
        .map(|entry| format!("{} {}", entry.method, entry.pattern))
        .collect();
    got.sort();
    let mut want: Vec<String> = [
        "GET /agents",
        "GET /active-branches",
        "GET /areqs",
        "GET /areqs/:key",
        "GET /executors",
        "GET /executors/fleet-availability",
        "GET /executors/summary",
        "GET /inbox",
        "GET /inbox/events",
        "GET /initiatives",
        "DELETE /inbox/items/:item_id/claim",
        "POST /inbox/items/:item_id/claim",
        "GET /manager/conversations",
        "GET /manager/conversations/:id",
        "GET /manager/conversations/:id/turns",
        "GET /sessions",
        "GET /sessions/:id",
        "GET /sessions/:id/domain-approvals",
        "GET /sessions/:id/events",
        "GET /sessions/:id/events/history",
        "GET /sessions/:id/info",
        "GET /sessions/:id/sudo-approvals",
        "GET /sessions/resolve",
        "GET /tasks",
        "GET /tasks/:id",
        "GET /tasks/:id/events",
        "GET /tasks/:id/feedback",
        "GET /tasks/:id/feedback/:fid",
        "GET /tasks/:id/sessions",
        "POST /manager/conversations",
        "POST /manager/conversations/:id/reopen",
        "POST /manager/conversations/:id/settle",
        "POST /manager/conversations/:id/turns",
        "POST /sessions",
        "POST /sessions/:id/domain-approvals/:rid/decision",
        "POST /sessions/:id/feedback/:request/respond",
        "POST /sessions/:id/input",
        "POST /sessions/:id/messages",
        "POST /sessions/:id/permissions/:req_id",
        "POST /sessions/:id/prompt",
        "POST /sessions/:id/sudo-approvals/:rid/decision",
        "POST /tasks",
        "POST /tasks/:id/feedback",
        "POST /tasks/:id/feedback/:fid/respond",
        "DELETE /tasks/:id/feedback/:fid",
        "PUT /tasks/:id/feedback/:fid/exploration",
        "GET /tasks/:id/feedback/:fid/content",
        "GET /tasks/:id/feedback/:fid/content/",
        "GET /tasks/:id/feedback/:fid/content/*path",
        "PUT /tasks/:id/feedback/:fid/content/*path",
        "DELETE /tasks/:id/feedback/:fid/content/*path",
    ]
    .iter()
    .map(|entry| entry.to_string())
    .collect();
    want.sort();
    assert_eq!(got, want);
    for entry in MANAGER_TOKEN_ALLOWLIST {
        assert!(
            !entry.why.is_empty(),
            "{} {} is not documented",
            entry.method,
            entry.pattern
        );
    }
}

/// A Manager token may call every feedback route (FM-AREQ55, approved
/// 2026-12-02 by ZK): create, list, read, withdraw, the exploration record and
/// the content routes, whose catch-all takes one or more plain segments and
/// nothing else. Odd spellings of them, and the routes beside them that are
/// not feedback routes (stop, delete, the terminal), are denied by the rule
/// before any handler runs.
///
/// Mutation: drop any feedback allowlist entry and its allowed case goes red;
/// let `*path` match zero segments, an empty or a dot segment and those
/// denied cases go red; add `POST /tasks/:id/stop`, `DELETE /tasks/:id` or
/// the terminal to the allowlist and those denied cases go red.
#[test]
fn the_manager_may_call_every_feedback_route_and_nothing_beside_them() {
    for (method, path) in [
        (Method::POST, "/api/v1/tasks/t-1/feedback"),
        (Method::GET, "/api/v1/tasks/t-1/feedback"),
        (Method::GET, "/api/v1/tasks/t-1/feedback/7"),
        (Method::DELETE, "/api/v1/tasks/t-1/feedback/7"),
        (Method::POST, "/api/v1/tasks/t-1/feedback/7/respond"),
        (Method::PUT, "/api/v1/tasks/t-1/feedback/7/exploration"),
        (Method::GET, "/api/v1/tasks/t-1/feedback/7/content"),
        (Method::GET, "/api/v1/tasks/t-1/feedback/7/content/"),
        (
            Method::GET,
            "/api/v1/tasks/t-1/feedback/7/content/index.html",
        ),
        (
            Method::PUT,
            "/api/v1/tasks/t-1/feedback/7/content/index.html",
        ),
        (
            Method::PUT,
            "/api/v1/tasks/t-1/feedback/7/content/assets/mockup.png",
        ),
        (
            Method::DELETE,
            "/api/v1/tasks/t-1/feedback/7/content/index.html",
        ),
    ] {
        assert!(may(method.clone(), path), "{method} {path} must be allowed");
    }
    for (method, path) in [
        (Method::PUT, "/api/v1/tasks/t-1/feedback"),
        (Method::DELETE, "/api/v1/tasks/t-1/feedback"),
        (Method::POST, "/api/v1/tasks//feedback"),
        (Method::POST, "/api/v1/tasks/t-1/feedback/"),
        (Method::POST, "/api/v1/tasks/t-1/feedback/7"),
        (
            Method::POST,
            "/api/v1/tasks/t-1/feedback/7/content/index.html",
        ),
        (Method::PUT, "/api/v1/tasks/t-1/feedback/7/content"),
        (Method::PUT, "/api/v1/tasks/t-1/feedback/7/content/"),
        (
            Method::PUT,
            "/api/v1/tasks/t-1/feedback/7/content//index.html",
        ),
        (Method::PUT, "/api/v1/tasks/t-1/feedback/7/content/a/"),
        (
            Method::PUT,
            "/api/v1/tasks/t-1/feedback/7/content/../../stop",
        ),
        (
            Method::PUT,
            "/api/v1/tasks/t-1/feedback/7/content/./index.html",
        ),
        (
            Method::PUT,
            "/api/v1/tasks/t-1/feedback//content/index.html",
        ),
        (
            Method::PUT,
            "/api/v1/tasks/t-1/feedback/7/contents/index.html",
        ),
        (Method::GET, "/api/v1/feedback-deliveries"),
        (Method::POST, "/api/v1/tasks/t-1/stop"),
        (Method::DELETE, "/api/v1/tasks/t-1"),
        (Method::POST, "/api/v1/sessions/s-1/stop"),
        (Method::DELETE, "/api/v1/sessions/s-1"),
        (Method::GET, "/api/v1/sessions/s-1/terminal"),
        (Method::GET, "/api/v1/sessions/s-1/pty"),
    ] {
        assert!(!may(method.clone(), path), "{method} {path} must be denied");
    }
}

/// Every allowlist entry names a route the router really has (a stale or
/// misspelt entry would silently allow nothing, or the wrong thing), and each
/// entry is allowed by the function, with HEAD following GET.
#[test]
fn every_allowlist_entry_is_a_real_route_and_is_allowed() {
    fn normalise(pattern: &str) -> String {
        pattern
            .split('/')
            .map(|segment| {
                if segment.starts_with(':') {
                    ":"
                } else {
                    segment
                }
            })
            .collect::<Vec<_>>()
            .join("/")
    }
    let source = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/server.rs"))
        .expect("read server.rs");
    let routes: std::collections::HashSet<String> = source
        .split('"')
        .skip(1)
        .step_by(2)
        .filter(|literal| literal.starts_with('/') && !literal.contains(' '))
        .map(normalise)
        .collect();
    for entry in MANAGER_TOKEN_ALLOWLIST {
        assert!(
            routes.contains(&normalise(entry.pattern)),
            "{} {} is not a route literal of server.rs",
            entry.method,
            entry.pattern
        );
        let concrete = format!("/api/v1{}", entry.pattern.replace(':', "x"));
        let method: Method = entry.method.parse().expect("a method");
        assert!(
            may(method, &concrete),
            "{} {concrete} is not allowed",
            entry.method
        );
        if entry.method == "GET" {
            assert!(
                may(Method::HEAD, &concrete),
                "HEAD {concrete} is not allowed"
            );
        }
    }
}

/// Odd spellings of an allowed path never reach an allowed entry: case,
/// percent-encoding, dot segments, a semicolon parameter and a stop route
/// hidden behind `/sessions/:id`.
///
/// Mutation: lower-case the comparison or decode the path before matching
/// and the decoded cases go red; let `:id` match more than one segment and
/// the `/stop` cases go red.
#[test]
fn odd_spellings_of_a_path_do_not_widen_the_allowlist() {
    for (method, path) in [
        (Method::GET, "/api/v1/Sessions"),
        (Method::GET, "/API/V1/sessions"),
        (Method::GET, "/api/v1/%73essions"),
        (Method::GET, "/api/v1/sessions%2Fs-1%2Fstop"),
        (Method::POST, "/api/v1/sessions/s-1/%73top"),
        (Method::POST, "/api/v1/sessions/s-1/stop"),
        (Method::POST, "/api/v1/sessions/s-1/./stop"),
        (Method::POST, "/api/v1/sessions/s-1/prompt/../stop"),
        (Method::POST, "/api/v1/sessions/%2e%2e/stop"),
        (Method::POST, "/api/v1/sessions/s-1/prompt/"),
        (Method::POST, "/api/v1/sessions/s-1/prompt/x"),
        (Method::GET, "/api/v1/sessions/s-1;x/terminal"),
        (Method::GET, "/api/v1/sessions/s-1/events/stream"),
        (
            Method::GET,
            "/api/v1/tasks/t-1/feedback/f-1/content/../../stop",
        ),
        (Method::GET, "/api/v1/executors/e-1"),
        (Method::DELETE, "/api/v1/sessions/s-1/prompt"),
        (Method::PATCH, "/api/v1/tasks"),
        (Method::CONNECT, "/api/v1/sessions"),
        (Method::TRACE, "/api/v1/sessions"),
    ] {
        assert!(!may(method.clone(), path), "{method} {path} must be denied");
    }
}

/// What the allowed reads return holds no credential the launch carried: a
/// task launched with an LLM provider key never shows that key to the
/// Manager's token on any read it may call.
///
/// Mutation: none that is cheap; if this fails, an allowed read leaks.
#[test]
fn the_allowed_reads_do_not_return_a_launch_credential() {
    run_large("manager-scope-no-launch-secret", || async {
        let hub = Hub::start(HubSpec::new(Shape::MultiTenant)).await;
        let manager = manager_session(&hub).await;
        let token = manager_token(&manager);
        let canary = "sk-canary-0f3a9c1d77b24e6a";
        let choice = manager_choice();
        let request = json!({
            "prompt": "a worker launched with a provider key",
            "repo": { "mode": "none" },
            "runtime": { "type": "local" },
            "output": { "format": "text", "flavor": "native" },
            "agents": [{
                "agent": { "software": choice.agent },
                "model": choice.model.clone().unwrap_or_default(),
            }],
            "llmProvider": {
                "baseUrl": "http://127.0.0.1:9/v1",
                "apiKey": canary,
            },
        });
        let (status, body) = hub.post(ORG_A, "/tasks", &request).await;
        let mut f = Findings::default();
        if !(200..300).contains(&status) {
            // The hub refuses a caller-supplied provider: nothing to leak.
            println!("the launch with a provider key was refused ({status}): {body}");
            f.finish();
            return;
        }
        let task = body["task_id"].as_str().expect("a task id").to_string();
        let session = body["session_ids"][0].as_str().expect("a session id").to_string();
        let reads = [
            "/sessions".to_string(),
            format!("/sessions/{session}"),
            format!("/sessions/{session}/info"),
            format!("/sessions/{session}/events/history"),
            "/tasks".to_string(),
            format!("/tasks/{task}"),
            format!("/tasks/{task}/sessions"),
            "/inbox".to_string(),
        ];
        for path in &reads {
            let (status, body) = send(&hub, &token, &Method::GET, path, &json!({})).await;
            f.check(!body.contains(canary), || {
                format!(
                    "GET {path} ({status}) returned the launch's provider key to the Manager token"
                )
            });
        }
        f.finish();
    });
}

/// `send`, with the `Authorization` header given whole.
async fn send_with_authorization(
    hub: &Hub,
    authorization: &str,
    method: &Method,
    path: &str,
) -> (u16, String) {
    let request = hub
        .client
        .request(method.clone(), hub.url(path))
        .header(reqwest::header::AUTHORIZATION, authorization)
        .timeout(Duration::from_secs(8));
    let Ok(response) = request.send().await else {
        return (0, "no answer within 8s".to_string());
    };
    let status = response.status().as_u16();
    (status, response.text().await.unwrap_or_default())
}

/// A Manager's credential keeps the Manager's limits however its scheme word
/// is spelled, on a single-user hub with REST authentication and on a
/// multi-tenant hub. After `Bearer `, `bearer ` or `BEARER ` it is read as
/// the Manager's: refused with the rule's `403` on a route outside the
/// allowlist, admitted on a read inside it. After a doubled scheme word, or
/// two spaces, it is refused `401` on both. The installer's own credential after `bearer `
/// reaches the same route outside the allowlist (the control).
///
/// Mutation: read the Manager claim only after the exact `Bearer ` while the
/// validators take the scheme word in any case, and the lower-case rows reach
/// the route outside the allowlist (red); let either tenant path validate the
/// credential after every leading `Bearer `, and that path's doubled rows are
/// not refused `401` (red).
///
/// @tag ah-rest-server
/// @tag security
/// @tag integration
#[test]
fn a_manager_credential_keeps_the_managers_limits_in_every_spelling_of_its_scheme() {
    run_large("manager-scope-scheme-spelling", || async {
        let mut f = Findings::default();
        let hubs = [
            (
                "single-user",
                HubSpec {
                    single_user_jwt: true,
                    ..HubSpec::new(Shape::SingleUser)
                },
                manager_hub::default_org(),
                ah_rest_server::manager_consent::LOCAL_OWNER_SUBJECT.to_string(),
            ),
            (
                "multi-tenant",
                HubSpec::new(Shape::MultiTenant),
                ORG_A,
                format!("installer-of-{ORG_A}"),
            ),
        ];
        for (label, spec, org, subject) in hubs {
            let hub = Hub::start(spec).await;
            hub.start_conversation(org, "a question for the Manager").await;
            let sessions = hub.manager_sessions_within(org, 1, DUE).await;
            let manager = sessions.first().expect("a Manager session")["id"]
                .as_str()
                .expect("an id")
                .to_string();
            let token = mint_manager_jwt_with(
                &config(),
                &subject,
                &TenantContext::new(TenantId::new(org).expect("a tenant id")),
                &manager,
                Duration::from_secs(600),
            )
            .expect("mint the Manager's credential");
            let (task, session) = worker_of(&hub, org).await;
            let outside = format!("/sessions/{session}/shares");
            let inside = format!("/tasks/{task}");
            assert!(
                !manager_token_may_call(&Method::GET, &format!("/api/v1{outside}")),
                "vacuity: GET {outside} is outside the allowlist"
            );
            assert!(
                manager_token_may_call(&Method::GET, &format!("/api/v1{inside}")),
                "vacuity: GET {inside} is inside the allowlist"
            );
            for scheme in ["Bearer ", "bearer ", "BEARER "] {
                let authorization = format!("{scheme}{token}");
                let (status, body) =
                    send_with_authorization(&hub, &authorization, &Method::GET, &outside).await;
                f.check(refused_by_the_rule(status, &body), || {
                    format!(
                        "{label}: a Manager credential after {scheme:?} reached GET {outside} \
                         outside the allowlist ({status}): {body}"
                    )
                });
                let (status, body) =
                    send_with_authorization(&hub, &authorization, &Method::GET, &inside).await;
                f.check((200..300).contains(&status), || {
                    format!(
                        "{label}: a Manager credential after {scheme:?} was refused GET {inside} \
                         inside the allowlist ({status}): {body}"
                    )
                });
            }
            for scheme in [
                "Bearer Bearer ",
                "bearer Bearer ",
                "Bearer bearer ",
                "Bearer  ",
            ] {
                let authorization = format!("{scheme}{token}");
                for path in [&outside, &inside] {
                    let (status, body) =
                        send_with_authorization(&hub, &authorization, &Method::GET, path).await;
                    f.check(status == 401, || {
                        format!(
                            "{label}: a Manager credential after {scheme:?} was not refused 401 \
                             on GET {path} ({status}): {body}"
                        )
                    });
                }
            }
            let installer = format!("bearer {}", bearer(org));
            let (status, body) =
                send_with_authorization(&hub, &installer, &Method::GET, &outside).await;
            f.check((200..300).contains(&status), || {
                format!(
                    "control, {label}: the installer's credential after \"bearer \" did not \
                     reach GET {outside} ({status}): {body}"
                )
            });
        }
        f.finish();
    });
}
