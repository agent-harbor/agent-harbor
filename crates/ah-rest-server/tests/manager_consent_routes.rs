// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros.
#![allow(clippy::disallowed_methods)]

//! The server enforces a session's consent against a Manager caller on the
//! ordinary routes (FM23 step 1; `specs/Manager-Agent.md` FM-AREQ8; operator
//! decisions of 2026-11-26 "approved 2026-11-26 by operator, relayed by
//! fm-mgr": B38, the Manager's credential is an owner JWT that carries a
//! server-set Manager-session claim, and the target's consent is checked
//! server-side).
//!
//! The hub is a multi-tenant in-process server with a Manager configured, as
//! `manager_fork_reply.rs` starts one; a tenant's bearer is the installer's
//! own token, and the Manager's token is minted by `mint_manager_jwt_with`
//! for a Manager session the server launched (its execution contract's caller
//! kind is `manager`). The routes are the ordinary ones: prompt, typed input,
//! a question's answer (session and task scoped) and a permission decision.

mod common;
#[path = "common/manager_hub.rs"]
mod manager_hub;

use std::time::Duration;

use ah_local_db::{TenantContext, TenantId};
use ah_rest_server::ServerConfig;
use ah_rest_server::manager_consent::{ActKind, consent_permits, mint_manager_jwt_with};
use ah_rest_server::models::SessionStore as _;
use manager_hub::{
    DUE, Findings, Hub, HubSpec, JWT_SECRET, Shape, bearer, manager_choice, run_large,
};
use reqwest::Method;
use serde_json::{Value, json};

const ORG_A: &str = "11111111-1111-4111-8111-111111111111";
const ORG_B: &str = "22222222-2222-4222-8222-222222222222";

/// A route that acts on a session, and the kind of act it is.
#[derive(Clone, Copy, Debug)]
enum Route {
    Prompt,
    Input,
    Answer,
    TaskAnswer,
    Permission,
}

const ROUTES: [Route; 5] = [
    Route::Prompt,
    Route::Input,
    Route::Answer,
    Route::TaskAnswer,
    Route::Permission,
];

impl Route {
    fn kind(self) -> ActKind {
        match self {
            Route::Prompt | Route::Input => ActKind::Prompt,
            // The answer routes raise a fresh feedback request the session
            // is not held on: an async one, answered under `feedback` (q7).
            Route::Answer | Route::TaskAnswer => ActKind::AnswerFeedback,
            Route::Permission => ActKind::DecidePermission,
        }
    }
}

/// A session of a tenant: its task and session ids.
#[derive(Clone, Debug)]
struct Target {
    task: String,
    session: String,
}

fn config() -> ServerConfig {
    ServerConfig {
        jwt_secret: Some(JWT_SECRET.to_string()),
        ..ServerConfig::default()
    }
}

fn tenant(org: &str) -> TenantContext {
    TenantContext::new(TenantId::new(org).expect("a tenant id"))
}

/// The token the server mints for `manager_session` of `org`.
fn manager_token(org: &str, manager_session: &str) -> String {
    mint_manager_jwt_with(
        &config(),
        &format!("installer-of-{org}"),
        &tenant(org),
        manager_session,
        Duration::from_secs(600),
    )
    .expect("mint the Manager's credential")
}

async fn hub() -> Hub {
    Hub::start(HubSpec::new(Shape::MultiTenant)).await
}

/// The id of the Manager session `org` has after a conversation turn.
async fn manager_session_of(hub: &Hub, org: &str) -> String {
    let message = format!("a question for the Manager of {org}");
    hub.start_conversation(org, &message).await;
    let sessions = hub.manager_sessions_within(org, 1, DUE).await;
    let id = sessions
        .first()
        .unwrap_or_else(|| panic!("{org} has no Manager session after its conversation turn"))["id"]
        .as_str()
        .expect("a session id")
        .to_string();
    id
}

/// An ordinary task of `org`, with a `manager` block covering `consent` when
/// given (the session's `--auto-answer`).
async fn target(hub: &Hub, org: &str, consent: Option<&[&str]>) -> Target {
    let choice = manager_choice();
    let mut request = json!({
        "prompt": "an ordinary worker",
        "repo": { "mode": "none" },
        "runtime": { "type": "local" },
        "output": { "format": "text", "flavor": "native" },
        "agents": [{
            "agent": { "software": choice.agent },
            "model": choice.model.clone().unwrap_or_default(),
        }],
    });
    if let Some(consent) = consent {
        request["manager"] = json!({ "autoAnswer": consent });
    }
    let (status, body) = hub.post(org, "/tasks", &request).await;
    assert!(
        (200..300).contains(&status),
        "the target task of {org} was refused ({status}): {body}"
    );
    Target {
        task: body["task_id"]
            .as_str()
            .unwrap_or_else(|| panic!("a task id: {body}"))
            .to_string(),
        session: body["session_ids"][0]
            .as_str()
            .unwrap_or_else(|| panic!("a session id: {body}"))
            .to_string(),
    }
}

/// The request that is `route` against `target`; the answer routes first
/// raise a fresh question as the installer.
async fn request_of(
    hub: &Hub,
    org: &str,
    target: &Target,
    route: Route,
) -> (Method, String, Value) {
    let session = &target.session;
    match route {
        Route::Prompt => (
            Method::POST,
            format!("/sessions/{session}/prompt"),
            json!({ "prompt": "please continue" }),
        ),
        Route::Input => (
            Method::POST,
            format!("/sessions/{session}/input"),
            json!({ "kind": "prompt", "payload": "please continue" }),
        ),
        Route::Permission => (
            Method::POST,
            format!("/sessions/{session}/permissions/req-1"),
            json!({ "allow": true }),
        ),
        Route::Answer | Route::TaskAnswer => {
            let (status, body) = hub
                .post(
                    org,
                    &format!("/tasks/{}/feedback", target.task),
                    &json!({
                        "type": "question",
                        "question": "SQLite or Postgres?",
                        "sessionId": session,
                    }),
                )
                .await;
            assert!(
                (200..300).contains(&status),
                "raise a question on {}: {status} {body}",
                target.task
            );
            let fid = body["id"].as_str().unwrap_or_else(|| panic!("a feedback id: {body}"));
            let path = match route {
                Route::Answer => format!("/sessions/{session}/feedback/{fid}/respond"),
                _ => format!("/tasks/{}/feedback/{fid}/respond", target.task),
            };
            (
                Method::POST,
                path,
                json!({ "response": { "text": "SQLite" } }),
            )
        }
    }
}

/// Send `route` against `target` with the Bearer `token`; the status and body.
async fn act(hub: &Hub, org: &str, target: &Target, route: Route, token: &str) -> (u16, Value) {
    let (method, path, body) = request_of(hub, org, target, route).await;
    send(hub, token, method, &path, &body).await
}

async fn send(hub: &Hub, token: &str, method: Method, path: &str, body: &Value) -> (u16, Value) {
    let response = hub
        .client
        .request(method.clone(), hub.url(path))
        .bearer_auth(token)
        .json(body)
        .send()
        .await
        .unwrap_or_else(|error| panic!("{method} {path}: {error}"));
    let status = response.status().as_u16();
    let text = response.text().await.unwrap_or_default();
    (
        status,
        serde_json::from_str(&text).unwrap_or(Value::String(text)),
    )
}

fn allowed(status: u16) -> bool {
    (200..300).contains(&status)
}

/// A Manager's token is refused 403, naming consent, on every route against
/// a session with no auto-answer block, a bare `continue` included.
///
/// Mutation: drop the consent check and this goes red; treat a missing block
/// as consenting to `continue` and this goes red.
#[test]
fn a_manager_jwt_is_refused_on_a_session_without_auto_answer() {
    run_large("manager-consent-refused", || async {
        let hub = hub().await;
        let manager = manager_session_of(&hub, ORG_A).await;
        let token = manager_token(ORG_A, &manager);
        let mut f = Findings::default();
        // A block that consents to nothing (`none`) is no consent either.
        for consent in [None, Some(&["none"][..])] {
            let target = target(&hub, ORG_A, consent).await;
            for route in ROUTES {
                let (status, body) = act(&hub, ORG_A, &target, route, &token).await;
                f.check(status == 403, || {
                    format!("{route:?} with consent {consent:?}: {status}, not 403: {body}")
                });
                f.check(body.to_string().contains("consent"), || {
                    format!("{route:?} with consent {consent:?}: the refusal does not name consent: {body}")
                });
            }
        }
        f.finish();
    });
}

/// A Manager acts only within the target's consent: a target that consents to
/// `feedback` takes an answer to the async feedback request it sent, one that
/// consents to `questions` refuses it (q7), a target that consents to
/// `permissions` takes a permission decision, a bare prompt is allowed to any
/// target that consented to something, and `all` allows everything.
///
/// Mutation: drop the consent check and this goes red.
#[test]
fn a_manager_jwt_acts_only_within_the_targets_consent() {
    run_large("manager-consent-within", || async {
        let hub = hub().await;
        let manager = manager_session_of(&hub, ORG_A).await;
        let token = manager_token(ORG_A, &manager);
        let mut f = Findings::default();
        for (consent, label) in [
            (&["questions"][..], "questions"),
            (&["permissions"][..], "permissions"),
            (&["feedback"][..], "feedback"),
            (&["all"][..], "all"),
        ] {
            let target = target(&hub, ORG_A, Some(consent)).await;
            for route in ROUTES {
                let want = match route.kind() {
                    ActKind::Prompt => true,
                    ActKind::AnswerQuestion => label == "questions" || label == "all",
                    ActKind::DecidePermission => label == "permissions" || label == "all",
                    ActKind::AnswerFeedback => label == "feedback" || label == "all",
                };
                let (status, body) = act(&hub, ORG_A, &target, route, &token).await;
                if want {
                    f.check(allowed(status), || {
                        format!("consent {label}: {route:?} is {status}, not allowed: {body}")
                    });
                } else {
                    f.check(status == 403, || {
                        format!("consent {label}: {route:?} is {status}, not 403: {body}")
                    });
                }
            }
        }
        f.finish();
    });
}

/// The installer's own token (no claim) is unchanged: it acts on a session
/// that gave no consent, on every route.
#[test]
fn the_installers_ordinary_jwt_is_unchanged() {
    run_large("manager-consent-installer", || async {
        let hub = hub().await;
        let _manager = manager_session_of(&hub, ORG_A).await;
        let installer = bearer(ORG_A);
        let target = target(&hub, ORG_A, None).await;
        let mut f = Findings::default();
        for route in ROUTES {
            let (status, body) = act(&hub, ORG_A, &target, route, &installer).await;
            f.check(allowed(status), || {
                format!("the installer's {route:?} is {status}, not allowed: {body}")
            });
        }
        // Smuggled markers are not the claim: a body field and a header name a
        // Manager session, and the request is still the installer's.
        let manager = manager_session_of(&hub, ORG_A).await;
        let (method, path, mut body) = request_of(&hub, ORG_A, &target, Route::Prompt).await;
        body["managerSession"] = json!(manager);
        let response = hub
            .client
            .request(method, hub.url(&path))
            .bearer_auth(&installer)
            .header("x-ah-manager-session", &manager)
            .json(&body)
            .send()
            .await
            .expect("the request");
        f.check(allowed(response.status().as_u16()), || {
            format!(
                "a body field and a header changed the installer's act: {}",
                response.status()
            )
        });
        f.finish();
    });
}

/// A claim naming a worker, a missing session or another tenant's Manager is
/// refused 403 on every route, even against a session that consents to all.
///
/// Mutation: take the Manager from a body field or label instead of the signed
/// claim and this goes red.
#[test]
fn a_claim_naming_a_worker_or_another_tenants_manager_is_refused() {
    run_large("manager-consent-claims", || async {
        let hub = hub().await;
        let _manager_a = manager_session_of(&hub, ORG_A).await;
        let manager_b = manager_session_of(&hub, ORG_B).await;
        let worker = target(&hub, ORG_A, None).await;
        let consenting = target(&hub, ORG_A, Some(&["all"])).await;
        let mut f = Findings::default();
        let claims = [
            ("a worker", worker.session.clone()),
            ("a missing session", "no-such-session".to_string()),
            ("another tenant's Manager", manager_b),
        ];
        for (who, claimed) in claims {
            let token = manager_token(ORG_A, &claimed);
            for route in ROUTES {
                let (status, body) = act(&hub, ORG_A, &consenting, route, &token).await;
                f.check(status == 403, || {
                    format!("a claim naming {who}: {route:?} is {status}, not 403: {body}")
                });
            }
        }
        // Negative control: the same target accepts the tenant's own Manager.
        let own = manager_session_of(&hub, ORG_A).await;
        let (status, body) = act(
            &hub,
            ORG_A,
            &consenting,
            Route::Prompt,
            &manager_token(ORG_A, &own),
        )
        .await;
        f.check(allowed(status), || {
            format!("control: the tenant's own Manager is {status}: {body}")
        });
        f.finish();
    });
}

/// A Manager's act on another tenant's session is 404, as the routes answer
/// the installer.
#[test]
fn a_manager_cannot_reach_another_tenants_session() {
    run_large("manager-consent-tenants", || async {
        let hub = hub().await;
        let manager_a = manager_session_of(&hub, ORG_A).await;
        let _manager_b = manager_session_of(&hub, ORG_B).await;
        let theirs = target(&hub, ORG_B, Some(&["all"])).await;
        let token = manager_token(ORG_A, &manager_a);
        let mut f = Findings::default();
        for route in [Route::Prompt, Route::Input, Route::Permission] {
            let (method, path, body) = request_of(&hub, ORG_B, &theirs, route).await;
            let (status, response) = send(&hub, &token, method, &path, &body).await;
            f.check(status == 404, || {
                format!("{route:?} on B's session is {status}, not 404: {response}")
            });
        }
        f.finish();
    });
}

/// A token that carries the claim but does not validate is refused 401 as any
/// bad JWT: a wrong signature, no signature (`alg: none`), and an expired one.
///
/// Mutation: read the claim from an unvalidated token and this goes red (the
/// forged token would act as the installer, or as a Manager).
#[test]
fn a_forged_claim_is_rejected() {
    use base64::Engine;
    use jsonwebtoken::{EncodingKey, Header, encode};
    run_large("manager-consent-forged", || async {
        let hub = hub().await;
        let manager = manager_session_of(&hub, ORG_A).await;
        let target = target(&hub, ORG_A, Some(&["all"])).await;
        let mut f = Findings::default();
        let claims = |exp: i64| {
            json!({
                "sub": "installer",
                "exp": exp,
                "org_id": ORG_A,
                "roles": ["owner"],
                "ah_manager_session": manager,
            })
        };
        let later = chrono::Utc::now().timestamp() + 600;
        let wrong_key = encode(
            &Header::default(),
            &claims(later),
            &EncodingKey::from_secret(b"not-the-deployment-key"),
        )
        .unwrap();
        let expired = encode(
            &Header::default(),
            &claims(chrono::Utc::now().timestamp() - 3600),
            &EncodingKey::from_secret(JWT_SECRET.as_bytes()),
        )
        .unwrap();
        let b64 = |bytes: &[u8]| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
        let unsigned = format!(
            "{}.{}.",
            b64(br#"{"alg":"none","typ":"JWT"}"#),
            b64(claims(later).to_string().as_bytes())
        );
        // A genuine token with the claim tampered after signing.
        let genuine = manager_token(ORG_A, &manager);
        let mut parts: Vec<String> = genuine.split('.').map(str::to_string).collect();
        let mut payload: Value = serde_json::from_slice(
            &base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(&parts[1]).unwrap(),
        )
        .unwrap();
        payload["ah_manager_session"] = json!("another-session");
        parts[1] = b64(payload.to_string().as_bytes());
        let tampered = parts.join(".");
        for (label, token) in [
            ("wrong key", wrong_key),
            ("unsigned", unsigned),
            ("expired", expired),
            ("tampered", tampered),
        ] {
            for route in [Route::Prompt, Route::Permission] {
                let (status, body) = act(&hub, ORG_A, &target, route, &token).await;
                f.check(status == 401, || {
                    format!(
                        "a {label} token with the claim: {route:?} is {status}, not 401: {body}"
                    )
                });
            }
        }
        // Control: the genuine token passes the same routes.
        let (status, body) = act(&hub, ORG_A, &target, Route::Prompt, &genuine).await;
        f.check(allowed(status), || {
            format!("control: the genuine token is {status}: {body}")
        });
        f.finish();
    });
}

/// The sudo and domain approval gates are permission decisions on a session, so
/// a Manager's token is held to the `permissions` consent on them too. The
/// installer's token and a consenting target pass the guard (the request id is
/// unknown, so the handler answers 404, never 403).
///
/// Mutation: mount the unguarded handlers (or drop the check) and this goes red.
#[test]
fn a_manager_jwt_cannot_decide_sudo_or_domain_gates_without_consent() {
    run_large("manager-consent-gates", || async {
        let hub = hub().await;
        let manager = manager_session_of(&hub, ORG_A).await;
        let token = manager_token(ORG_A, &manager);
        let installer = bearer(ORG_A);
        let mut f = Findings::default();
        for (consent, permitted) in [
            (None, false),
            (Some(&["none"][..]), false),
            (Some(&["questions"][..]), false),
            (Some(&["permissions"][..]), true),
            (Some(&["all"][..]), true),
        ] {
            let target = target(&hub, ORG_A, consent).await;
            for kind in ["sudo", "domain"] {
                let path = format!(
                    "/sessions/{}/{kind}-approvals/987654/decision",
                    target.session
                );
                let body = json!({ "decision": { "action": "allow" } });
                let (status, answer) = send(&hub, &token, Method::POST, &path, &body).await;
                if permitted {
                    f.check(status != 403 && status != 401, || {
                        format!("{kind} with consent {consent:?}: {status}, a refusal: {answer}")
                    });
                } else {
                    f.check(status == 403 && answer.to_string().contains("consent"), || {
                        format!("{kind} with consent {consent:?}: {status}, not a 403 on consent: {answer}")
                    });
                }
                let (status, answer) = send(&hub, &installer, Method::POST, &path, &body).await;
                f.check(status != 403 && status != 401, || {
                    format!("the installer's {kind} with consent {consent:?}: {status}: {answer}")
                });
            }
        }
        f.finish();
    });
}

/// The consent rule is the framework's: every category set maps onto the same
/// answer `ConsentBoundary` gives, and a missing block, an empty set and
/// `none` consent to nothing (the one deliberate difference from the
/// framework, whose `allow_continue` is always true).
#[test]
fn the_consent_rule_pins_the_managers_own_boundary() {
    use ah_domain_types::AutoAnswerCategory as C;
    use ah_manager_agent::decision::consent_boundary_from_categories;
    use ah_rest_api_contract::ManagerRequest;
    let sets: Vec<Vec<C>> = vec![
        vec![C::Questions],
        vec![C::Permissions],
        vec![C::Feedback],
        vec![C::ProductDecisions],
        vec![C::SafetyPrompts],
        vec![C::All],
        vec![C::Questions, C::Permissions],
        vec![C::None],
        vec![C::None, C::Questions],
    ];
    for set in sets {
        let block = ManagerRequest {
            auto_answer: set.clone(),
            ..ManagerRequest::default()
        };
        let boundary = consent_boundary_from_categories(&block.effective_auto_answer());
        let some = set.iter().any(|c| *c != C::None);
        assert_eq!(
            consent_permits(Some(&block), ActKind::Prompt),
            some && boundary.allow_continue,
            "{set:?}"
        );
        assert_eq!(
            consent_permits(Some(&block), ActKind::AnswerQuestion),
            boundary.allow_answer_blocking,
            "{set:?}"
        );
        assert_eq!(
            consent_permits(Some(&block), ActKind::DecidePermission),
            boundary.allow_answer_permission,
            "{set:?}"
        );
        assert_eq!(
            consent_permits(Some(&block), ActKind::AnswerFeedback),
            boundary.allow_async_feedback,
            "{set:?}"
        );
    }
    for kind in [
        ActKind::Prompt,
        ActKind::AnswerQuestion,
        ActKind::DecidePermission,
        ActKind::AnswerFeedback,
    ] {
        assert!(!consent_permits(None, kind), "no block, {kind:?}");
        let empty = ManagerRequest::default();
        assert!(!consent_permits(Some(&empty), kind), "empty set, {kind:?}");
    }
}

/// FM23 step 3a (`ah inbox answer` and `ah inbox approve`, FM-AREQ54; B32,
/// "decided 2026-11-26 by operator, relayed by fm-mgr"). The commands read the
/// inbox and then post to the session's question-answer route
/// (`AnswerQuestion`) or its permission route (`DecidePermission`): no new
/// route. As a Manager, the inbox read is allowed, an answer needs the target's
/// `questions` consent, an approval needs `permissions`, a target with no
/// consent takes neither (403 naming consent), and another tenant's session is
/// 404 for both.
///
/// Mutation: dropping `enforce_manager_consent` from the question-answer or the
/// permission route turns this red.
#[test]
fn the_inbox_answer_and_approve_routes_need_the_matching_consent() {
    run_large("manager-inbox-acts-consent", || async {
        let hub = hub().await;
        let manager = manager_session_of(&hub, ORG_A).await;
        let _manager_b = manager_session_of(&hub, ORG_B).await;
        let token = manager_token(ORG_A, &manager);
        let mut f = Findings::default();

        let (status, body) = send(&hub, &token, Method::GET, "/inbox", &Value::Null).await;
        f.check(allowed(status), || {
            format!("the Manager's read of the inbox is {status}: {body}")
        });

        for (consent, answer_ok, approve_ok) in [
            (None, false, false),
            (Some(&["none"][..]), false, false),
            // The answer route answers an async feedback request here, which
            // `feedback` covers and `questions` alone does not (q7).
            (Some(&["questions"][..]), false, false),
            (Some(&["feedback"][..]), true, false),
            (Some(&["permissions"][..]), false, true),
            (Some(&["all"][..]), true, true),
        ] {
            let target = target(&hub, ORG_A, consent).await;
            for (route, want) in [(Route::Answer, answer_ok), (Route::Permission, approve_ok)] {
                let (status, body) = act(&hub, ORG_A, &target, route, &token).await;
                if want {
                    f.check(allowed(status), || {
                        format!("consent {consent:?}: {route:?} is {status}, not allowed: {body}")
                    });
                } else {
                    f.check(status == 403, || {
                        format!("consent {consent:?}: {route:?} is {status}, not 403: {body}")
                    });
                    f.check(body.to_string().contains("consent"), || {
                        format!("consent {consent:?}: {route:?} does not name consent: {body}")
                    });
                }
            }
        }

        // Another tenant's session is 404 on both, even when it consents to all.
        let theirs = target(&hub, ORG_B, Some(&["all"])).await;
        for route in [Route::Answer, Route::Permission] {
            let (method, path, body) = request_of(&hub, ORG_B, &theirs, route).await;
            let (status, response) = send(&hub, &token, method, &path, &body).await;
            f.check(status == 404, || {
                format!("{route:?} on B's session is {status}, not 404: {response}")
            });
        }
        f.finish();
    });
}

/// The operator decides approval requests (AREQs, proposals, dispatches): a
/// Manager's token is refused by the allowlist on every route that decides one,
/// before any handler, even against a session that consents to everything,
/// while the installer's own token is not refused by that rule. This is why
/// `ah inbox approve` takes only a session permission gate.
///
/// Mutation: adding one of these routes to `MANAGER_TOKEN_ALLOWLIST` turns this
/// red.
#[test]
fn approval_request_decisions_stay_denied_to_a_manager_token() {
    run_large("manager-inbox-acts-areq", || async {
        let hub = hub().await;
        let manager = manager_session_of(&hub, ORG_A).await;
        let token = manager_token(ORG_A, &manager);
        let installer = bearer(ORG_A);
        let target = target(&hub, ORG_A, Some(&["all"])).await;
        let session = &target.session;
        let mut f = Findings::default();
        let routes = [
            "/approval-requests/ar-1/decision".to_string(),
            "/areqs/FM-AREQ1/approve".to_string(),
            "/areqs/FM-AREQ1/reject".to_string(),
            "/proposals/p-1/approve".to_string(),
            "/conversation-dispatches/d-1/approve".to_string(),
            "/conversation-dispatches/d-1/reject".to_string(),
            format!("/sessions/{session}/suggestions/s-1/approve"),
        ];
        let body = json!({ "decision": "approve", "claimant": "manager" });
        for path in routes {
            let (status, response) = send(&hub, &token, Method::POST, &path, &body).await;
            f.check(
                status == 403
                    && response.to_string().contains("a Manager token may not call this route"),
                || format!("POST {path} with a Manager token is {status}: {response}"),
            );
            let (status, response) = send(&hub, &installer, Method::POST, &path, &body).await;
            f.check(
                !response
                    .to_string()
                    .contains("a Manager token may not call this route"),
                || format!("POST {path} with the installer's token was refused by the Manager rule ({status}): {response}"),
            );
        }
        f.finish();
    });
}

/// What `ah inbox answer` and `ah inbox approve` send for an item of the real
/// `GET /inbox`: the session and request the item names, and the same route and
/// body the CLI posts (`plan_answer`, `plan_approve`).
fn cli_act(item: &Value, approve: bool) -> (String, Value) {
    let session = item["session"]["id"].as_str().expect("the item's session");
    let request = item["requestId"].as_str().expect("the item's request");
    let body = if approve {
        json!({ "response": { "confirm": true } })
    } else {
        json!({ "response": { "text": "SQLite" } })
    };
    (
        format!("/sessions/{session}/feedback/{request}/respond"),
        body,
    )
}

/// Park `session` on a question (`gate` false) or a permission gate (`gate`
/// true) as an agent does, so the real inbox lists it.
async fn park(hub: &Hub, session: &str, gate: bool) {
    use ah_rest_api_contract::{
        PermissionOptionKind, SessionAgentQuestionKind, SessionAgentQuestionOption, SessionEvent,
    };
    let store = &hub.harness.as_ref().expect("an in-process hub").session_store;
    let now = chrono::Utc::now().timestamp_millis() as u64;
    let request = if gate { "gate-1" } else { "q-1" };
    let option = |id: &str, label: &str, permission| SessionAgentQuestionOption {
        id: Some(id.to_string()),
        label: label.to_string(),
        permission,
        ..Default::default()
    };
    let (options, prompt) = if gate {
        (
            vec![
                option(
                    "always",
                    "Always allow",
                    Some(PermissionOptionKind::AllowAlways),
                ),
                option("once", "Allow once", Some(PermissionOptionKind::AllowOnce)),
                option("reject", "Reject", Some(PermissionOptionKind::RejectOnce)),
            ],
            "Run `rm -rf build`?",
        )
    } else {
        (Vec::new(), "SQLite or Postgres?")
    };
    for event in [
        SessionEvent::agent_question(
            request,
            SessionAgentQuestionKind::FreeForm,
            prompt,
            &options,
            now,
        ),
        SessionEvent::session_awaiting_input(request, now),
    ] {
        store.add_session_event(session, event).await.expect("park the session");
    }
}

/// The item of the real inbox (read as `token`) of `session`.
async fn inbox_item_of(hub: &Hub, token: &str, session: &str, kind: &str) -> Value {
    let (status, body) = send(hub, token, Method::GET, "/inbox", &Value::Null).await;
    assert!(
        allowed(status),
        "the Manager reads the inbox: {status} {body}"
    );
    body["items"]
        .as_array()
        .and_then(|items| {
            items
                .iter()
                .find(|item| item["session"]["id"] == session && item["kind"] == kind)
        })
        .unwrap_or_else(|| panic!("no {kind} item of {session} in the inbox: {body}"))
        .clone()
}

/// End to end on a real parked question and a real parked permission gate (the
/// items come from the hub's `GET /inbox`, not a stub): the Manager's `answer`
/// needs the target's `questions` consent, its `approve` needs `permissions`,
/// and a gate is a permission whichever way it is answered: `questions` alone
/// does not let the Manager release a gate by answering it "Allow once" or with
/// `confirm`. Refused without consent; the act is on the path's session, so
/// another tenant's session (named by a crafted path) is 404.
///
/// Mutation: letting the question-answer route treat a gate as a question
/// (`ActKind::AnswerQuestion`) turns the gate rows red.
#[test]
fn inbox_answer_and_approve_on_real_inbox_items_follow_the_targets_consent() {
    run_large("manager-inbox-acts-real-items", || async {
        let hub = hub().await;
        let manager = manager_session_of(&hub, ORG_A).await;
        let token = manager_token(ORG_A, &manager);
        let mut f = Findings::default();

        // (consent, may answer the question, may approve the gate)
        for (consent, answer_ok, approve_ok) in [
            (None, false, false),
            (Some(&["none"][..]), false, false),
            (Some(&["questions"][..]), true, false),
            (Some(&["permissions"][..]), false, true),
            (Some(&["all"][..]), true, true),
        ] {
            let target = target(&hub, ORG_A, consent).await;
            park(&hub, &target.session, false).await;
            let question = inbox_item_of(&hub, &token, &target.session, "blocked_question").await;
            let (path, body) = cli_act(&question, false);
            let (status, response) = send(&hub, &token, Method::POST, &path, &body).await;
            f.check(allowed(status) == answer_ok && (answer_ok || status == 403), || {
                format!("consent {consent:?}: answer is {status}, wanted allowed={answer_ok}: {response}")
            });
            // A second session parked on a permission gate (same consent).
            let gate_target = self::target(&hub, ORG_A, consent).await;
            park(&hub, &gate_target.session, true).await;
            let gate = inbox_item_of(&hub, &token, &gate_target.session, "permission_gate").await;
            let (path, body) = cli_act(&gate, true);
            let (status, response) = send(&hub, &token, Method::POST, &path, &body).await;
            f.check(allowed(status) == approve_ok && (approve_ok || status == 403), || {
                format!("consent {consent:?}: approve is {status}, wanted allowed={approve_ok}: {response}")
            });
            // A gate answered as free text is the same decision.
            let (path, _) = cli_act(&gate, true);
            let text = json!({ "response": { "text": "Allow once" } });
            let (status, response) = send(&hub, &token, Method::POST, &path, &text).await;
            f.check(allowed(status) == approve_ok && (approve_ok || status == 403), || {
                format!("consent {consent:?}: a gate answered as text is {status}, wanted allowed={approve_ok}: {response}")
            });
        }

        // A crafted path naming another tenant's session: 404 for both acts.
        let theirs = target(&hub, ORG_B, Some(&["all"])).await;
        let _manager_b = manager_session_of(&hub, ORG_B).await;
        for (name, body) in [
            ("answer", json!({ "response": { "text": "x" } })),
            ("approve", json!({ "response": { "confirm": true } })),
        ] {
            let path = format!("/sessions/{}/feedback/q-1/respond", theirs.session);
            let (status, response) = send(&hub, &token, Method::POST, &path, &body).await;
            f.check(status == 404, || {
                format!("{name} on B's session is {status}: {response}")
            });
        }
        f.finish();
    });
}

// ---------------------------------------------------------------------------
// A Manager session's own claim (`specs/REST-Service/API.md` § Claim an inbox
// item, "A Manager session's own claim"; the issue
// `issues/2026-12-06-a-manager-session-cannot-claim-an-inbox-item-with-its-own-credential.org`).
// ---------------------------------------------------------------------------

/// `POST /api/v1/inbox/items/{item}/claim` with `authorization` (a full
/// header value), and `body` when given (no body at all otherwise).
async fn claim_with(
    hub: &Hub,
    authorization: &str,
    item: &str,
    body: Option<&Value>,
) -> (u16, Value) {
    let mut request = hub
        .client
        .post(hub.url(&format!("/inbox/items/{item}/claim")))
        .header(reqwest::header::AUTHORIZATION, authorization);
    if let Some(body) = body {
        request = request.json(body);
    }
    answer_of(request).await
}

/// `DELETE /api/v1/inbox/items/{item}/claim` with `authorization`, naming
/// `claimant` in the query when given.
async fn release_with(
    hub: &Hub,
    authorization: &str,
    item: &str,
    claimant: Option<&str>,
) -> (u16, Value) {
    let mut request = hub
        .client
        .delete(hub.url(&format!("/inbox/items/{item}/claim")))
        .header(reqwest::header::AUTHORIZATION, authorization);
    if let Some(claimant) = claimant {
        request = request.query(&[("claimant", claimant)]);
    }
    answer_of(request).await
}

async fn answer_of(request: reqwest::RequestBuilder) -> (u16, Value) {
    let response = request.send().await.expect("the hub answers");
    let status = response.status().as_u16();
    let text = response.text().await.unwrap_or_default();
    (
        status,
        serde_json::from_str(&text).unwrap_or(Value::String(text)),
    )
}

fn bearer_header(token: &str) -> String {
    format!("Bearer {token}")
}

/// The claim the hub holds on `item` now: its claimant and expiry.
fn hub_holder(hub: &Hub, item: &str) -> Option<(String, u64)> {
    let now = u64::try_from(chrono::Utc::now().timestamp_millis()).expect("positive time");
    hub.server_config
        .as_ref()
        .expect("an in-process hub")
        .inbox_claims
        .holder(item, now)
        .map(|claim| (claim.claimant, claim.expires_at_ms))
}

/// Two distinct Manager sessions of `org`: one conversation each.
async fn two_manager_sessions(hub: &Hub, org: &str) -> (String, String) {
    hub.start_conversation(org, "the first question for the Manager").await;
    hub.start_conversation(org, "the second question for the Manager").await;
    let sessions = hub.manager_sessions_within(org, 2, DUE).await;
    let ids: Vec<String> = sessions
        .iter()
        .filter_map(|session| session["id"].as_str().map(str::to_string))
        .collect();
    assert!(
        ids.len() >= 2,
        "premise: two conversations give {org} two Manager sessions: {ids:?}"
    );
    (ids[0].clone(), ids[1].clone())
}

/// A session of `org` consenting to `consent`, parked on a question (`gate`
/// false) or a permission gate (`gate` true): its session and its item's id,
/// as the hub's real inbox lists it.
async fn parked_item(
    hub: &Hub,
    org: &str,
    token: &str,
    consent: Option<&[&str]>,
    gate: bool,
) -> (String, String) {
    let target = target(hub, org, consent).await;
    park(hub, &target.session, gate).await;
    let kind = if gate {
        "permission_gate"
    } else {
        "blocked_question"
    };
    let item = inbox_item_of(hub, token, &target.session, kind).await;
    (
        target.session,
        item["id"].as_str().expect("the item's id").to_string(),
    )
}

/// Issue test 1. A Manager session claims a consented item with its own
/// token and no claimant: the claim is recorded under its session id. A
/// second Manager session's token is then refused `409` naming the first;
/// the first renews (`200`, naming itself in the body this time) and
/// releases (`204`, no query), and the item is free again. A claim with no
/// body at all is the same claim.
///
/// Mutation: drop the routes from `MANAGER_TOKEN_ALLOWLIST` and every
/// Manager call here is the rule's `403`.
#[test]
fn a_manager_session_claims_renews_and_releases_under_its_own_id() {
    run_large("manager-own-claim", || async {
        let hub = hub().await;
        let (first, second) = two_manager_sessions(&hub, ORG_A).await;
        let first_token = bearer_header(&manager_token(ORG_A, &first));
        let second_token = bearer_header(&manager_token(ORG_A, &second));
        let (_, item) = parked_item(
            &hub,
            ORG_A,
            &manager_token(ORG_A, &first),
            Some(&["questions"]),
            false,
        )
        .await;
        let mut f = Findings::default();

        let (status, body) = claim_with(&hub, &first_token, &item, Some(&json!({}))).await;
        f.check(status == 200 && body["claimant"] == first.as_str(), || {
            format!("the first Manager's claim is {status}, wanted 200 under {first}: {body}")
        });
        f.check(
            hub_holder(&hub, &item).map(|(claimant, _)| claimant) == Some(first.clone()),
            || format!("the hub holds {:?}, not {first}", hub_holder(&hub, &item)),
        );

        let (status, body) = claim_with(&hub, &second_token, &item, Some(&json!({}))).await;
        f.check(status == 409 && body["claimant"] == first.as_str(), || {
            format!("the second Manager's claim is {status}, wanted 409 naming {first}: {body}")
        });

        let (status, body) = claim_with(
            &hub,
            &first_token,
            &item,
            Some(&json!({ "claimant": first })),
        )
        .await;
        f.check(status == 200 && body["claimant"] == first.as_str(), || {
            format!("the first Manager's renewal is {status}: {body}")
        });

        let (status, body) = release_with(&hub, &first_token, &item, None).await;
        f.check(status == 204, || {
            format!("the first Manager's release is {status}: {body}")
        });
        f.check(hub_holder(&hub, &item).is_none(), || {
            format!("the release left {:?}", hub_holder(&hub, &item))
        });

        // No body at all, released naming itself in the query.
        let (status, body) = claim_with(&hub, &second_token, &item, None).await;
        f.check(status == 200 && body["claimant"] == second.as_str(), || {
            format!("a bodiless claim is {status}, wanted 200 under {second}: {body}")
        });
        let (status, body) = release_with(&hub, &second_token, &item, Some(&second)).await;
        f.check(status == 204 && hub_holder(&hub, &item).is_none(), || {
            format!(
                "a release naming itself is {status} ({body}), holder {:?}",
                hub_holder(&hub, &item)
            )
        });
        f.finish();
    });
}

/// Issue test 2. A Manager token never claims, renews or releases as anyone
/// else: a body or query claimant naming an `evaluation-scheduler:` key or
/// another session is refused `403`, on claim and on release, and the held
/// claim is unchanged (same holder, same expiry).
///
/// Mutation: take the body's claimant instead of the token's session id and
/// this goes red.
#[test]
fn a_manager_token_cannot_claim_or_release_as_another_claimant() {
    run_large("manager-own-claim-claimant", || async {
        let hub = hub().await;
        let (first, second) = two_manager_sessions(&hub, ORG_A).await;
        let first_token = bearer_header(&manager_token(ORG_A, &first));
        let second_token = bearer_header(&manager_token(ORG_A, &second));
        let (_, item) = parked_item(
            &hub,
            ORG_A,
            &manager_token(ORG_A, &first),
            Some(&["all"]),
            false,
        )
        .await;
        let mut f = Findings::default();
        let (status, body) = claim_with(&hub, &first_token, &item, None).await;
        assert_eq!(status, 200, "premise: the first Manager claims: {body}");
        let held = hub_holder(&hub, &item);
        let scheduler = "evaluation-scheduler:3b1f";

        for (who, token, claimant) in [
            ("the first", &first_token, scheduler),
            ("the first", &first_token, second.as_str()),
            ("the second", &second_token, scheduler),
            ("the second", &second_token, first.as_str()),
        ] {
            let (status, body) =
                claim_with(&hub, token, &item, Some(&json!({ "claimant": claimant }))).await;
            f.check(status == 403, || {
                format!("{who} Manager claiming as {claimant} is {status}, not 403: {body}")
            });
            let (status, body) = release_with(&hub, token, &item, Some(claimant)).await;
            f.check(status == 403, || {
                format!("{who} Manager releasing as {claimant} is {status}, not 403: {body}")
            });
            f.check(hub_holder(&hub, &item) == held, || {
                format!(
                    "{who} Manager as {claimant} changed the claim: {held:?} -> {:?}",
                    hub_holder(&hub, &item)
                )
            });
        }

        // The second Manager releasing under its own id (no claimant) frees
        // nothing it does not hold: `204`, the first's claim unchanged.
        let (status, body) = release_with(&hub, &second_token, &item, None).await;
        f.check(status == 204 && hub_holder(&hub, &item) == held, || {
            format!(
                "the second Manager's own release is {status} ({body}): {held:?} -> {:?}",
                hub_holder(&hub, &item)
            )
        });

        // Another tenant's Manager does not see the item: its claim is `404`,
        // its release a no-op `204`, and the claim is unchanged.
        let other = manager_session_of(&hub, ORG_B).await;
        let other_token = bearer_header(&manager_token(ORG_B, &other));
        let (status, body) = claim_with(&hub, &other_token, &item, None).await;
        f.check(status == 404, || {
            format!("another tenant's Manager claiming is {status}, not 404: {body}")
        });
        let (status, body) = release_with(&hub, &other_token, &item, None).await;
        f.check(status == 204 && hub_holder(&hub, &item) == held, || {
            format!(
                "another tenant's Manager releasing is {status} ({body}): {held:?} -> {:?}",
                hub_holder(&hub, &item)
            )
        });
        f.finish();
    });
}

/// The act a Manager's claim needs per item kind: a question's and a gate's
/// as the scheduler tells them apart (a blocked question without its text
/// may be a gate), a prompt for an ended turn, and none for the kinds that
/// are a person's to decide, whose claim is refused whatever the consent.
#[test]
fn a_manager_claim_needs_the_act_its_item_kind_asks_for() {
    use ah_inbox::InboxItemKind as Kind;
    use ah_rest_server::manager_consent::act_for_item;
    let cases = [
        (Kind::BlockedQuestion, true, Some(ActKind::AnswerQuestion)),
        (
            Kind::BlockedQuestion,
            false,
            Some(ActKind::DecidePermission),
        ),
        (Kind::PermissionGate, false, Some(ActKind::DecidePermission)),
        (Kind::PermissionGate, true, Some(ActKind::DecidePermission)),
        (Kind::EndedTurn, false, Some(ActKind::Prompt)),
        (Kind::LoginRequest, false, None),
        (Kind::ApprovalRequest, false, None),
        (Kind::BudgetApprovalRequired, false, None),
        (Kind::AsyncFeedback, true, Some(ActKind::AnswerFeedback)),
        (Kind::SecurityApproval, false, None),
        (Kind::AreqApproval, false, None),
        (Kind::InteractiveCommand, false, None),
    ];
    for (kind, has_question, want) in cases {
        assert_eq!(
            act_for_item(kind, has_question),
            want,
            "{kind:?} (question text: {has_question})"
        );
    }
}

/// Issue test 3. A Manager's claim needs the item session's consent to the
/// item's act: `questions` (or `all`) for a question, `permissions` (or
/// `all`) for a held permission gate. No block, `none`, and a set that covers
/// only something else are refused `403` naming consent, and the item stays
/// unclaimed. A release needs no consent.
///
/// Mutation: drop the consent check from the claim and this goes red.
#[test]
fn a_manager_claim_needs_the_items_session_consent() {
    run_large("manager-own-claim-consent", || async {
        let hub = hub().await;
        let manager = manager_session_of(&hub, ORG_A).await;
        let raw = manager_token(ORG_A, &manager);
        let token = bearer_header(&raw);
        let mut f = Findings::default();
        // (consent, may claim the question, may claim the gate)
        for (consent, question_ok, gate_ok) in [
            (None, false, false),
            (Some(&["none"][..]), false, false),
            (Some(&["feedback"][..]), false, false),
            (Some(&["questions"][..]), true, false),
            (Some(&["permissions"][..]), false, true),
            (Some(&["all"][..]), true, true),
        ] {
            for (gate, want) in [(false, question_ok), (true, gate_ok)] {
                let (_, item) = parked_item(&hub, ORG_A, &raw, consent, gate).await;
                let what = if gate { "gate" } else { "question" };
                let (status, body) = claim_with(&hub, &token, &item, None).await;
                if want {
                    f.check(
                        status == 200 && body["claimant"] == manager.as_str(),
                        || format!("consent {consent:?}: the {what} claim is {status}: {body}"),
                    );
                } else {
                    f.check(
                        status == 403 && body.to_string().contains("consent"),
                        || {
                            format!(
                                "consent {consent:?}: the {what} claim is {status}, not a 403 \
                                 naming consent: {body}"
                            )
                        },
                    );
                    f.check(hub_holder(&hub, &item).is_none(), || {
                        format!(
                            "consent {consent:?}: the refused {what} claim left {:?}",
                            hub_holder(&hub, &item)
                        )
                    });
                }
                // A release needs no consent.
                let (status, body) = release_with(&hub, &token, &item, None).await;
                f.check(status == 204 && hub_holder(&hub, &item).is_none(), || {
                    format!("consent {consent:?}: the {what} release is {status}: {body}")
                });
            }
        }
        f.finish();
    });
}

/// Issue test 4, the negative controls. An agent's credentials stay refused
/// on both claim routes: a session capability token and an SDK token, under
/// any claimant. A Manager token stays refused on § Deliver a Manager
/// decision. The installer's own token still names its claimant: a claim
/// without one is `400`, a release without one too.
///
/// Mutation: let the claim route take an agent credential, or put the
/// decision route on the allowlist, and this goes red.
#[test]
fn agent_credentials_stay_refused_and_a_manager_never_delivers_a_decision() {
    run_large("manager-own-claim-controls", || async {
        let hub = hub().await;
        let manager = manager_session_of(&hub, ORG_A).await;
        let raw = manager_token(ORG_A, &manager);
        let (session, item) = parked_item(&hub, ORG_A, &raw, Some(&["all"]), false).await;
        let harness = hub.harness.as_ref().expect("an in-process hub");
        let capability = harness
            .sdk_tokens
            .mint_session_capability_token(&session, &[])
            .expect("mint a session capability token");
        let sdk = harness.sdk_tokens.mint_manager_token(&session).expect("mint an SDK token");
        let mut f = Findings::default();
        for authorization in [
            format!("AhSessionToken {capability}"),
            format!("AhSdkToken {sdk}"),
        ] {
            for claimant in [
                manager.as_str(),
                "evaluation-scheduler:3b1f",
                session.as_str(),
            ] {
                let (status, body) = claim_with(
                    &hub,
                    &authorization,
                    &item,
                    Some(&json!({ "claimant": claimant })),
                )
                .await;
                f.check(status == 403, || {
                    format!("{authorization} claiming as {claimant}: {status}, not 403: {body}")
                });
                let (status, body) =
                    release_with(&hub, &authorization, &item, Some(claimant)).await;
                f.check(status == 403, || {
                    format!("{authorization} releasing as {claimant}: {status}, not 403: {body}")
                });
            }
        }
        f.check(hub_holder(&hub, &item).is_none(), || {
            format!("an agent credential took {:?}", hub_holder(&hub, &item))
        });

        let decision = json!({
            "itemId": item,
            "claimant": manager,
            "decision": { "kind": "answer", "text": "SQLite" },
        });
        let (status, body) = send(
            &hub,
            &raw,
            Method::POST,
            &format!("/sessions/{session}/manager-decision"),
            &decision,
        )
        .await;
        f.check(
            status == 403 && body.to_string().contains("a Manager token may not call this route"),
            || format!("a Manager token's decision is {status}, not the rule's 403: {body}"),
        );

        let installer = bearer_header(&bearer(ORG_A));
        let (status, body) = claim_with(&hub, &installer, &item, Some(&json!({}))).await;
        f.check(status == 400, || {
            format!("the installer's claim without a claimant is {status}, not 400: {body}")
        });
        let (status, body) = release_with(&hub, &installer, &item, None).await;
        f.check(status == 400, || {
            format!("the installer's release without a claimant is {status}, not 400: {body}")
        });
        f.finish();
    });
}

/// Issue test 5. A direct session's item claimed with a Manager token on the
/// hub is taken at its origin, down the origin's reverse stream, under the
/// Manager session's id: one claim, the origin's, relayed unchanged, and none
/// on the hub. The release goes the same way. The origin is played by the
/// test over the real `GET /api/v1/daemon-channel` stream and its answer
/// route, as a daemon does; the hub is single-user with REST authentication,
/// which is where direct sessions are registered.
///
/// Mutation: relay the body's claimant instead of the token's session id and
/// the claimant the origin sees goes wrong.
#[test]
fn a_manager_claim_on_a_direct_sessions_item_is_taken_at_its_origin() {
    run_large("manager-own-claim-direct", || async {
        use ah_rest_api_contract::{
            DAEMON_CHANNEL_REQUEST_EVENT, DIRECT_SESSION_ORIGIN_HEADER, DaemonDiffAnswer,
            DirectSessionRegistration, ManagerRequest, SessionStatus,
        };
        use ah_rest_server::daemon_channel::DaemonChannelRequest;
        const ORIGIN: &str = "device-origin";
        const SESSION: &str = "direct-manager-claim";

        let hub = Hub::start(HubSpec {
            single_user_jwt: true,
            ..HubSpec::new(Shape::SingleUser)
        })
        .await;
        let org = manager_hub::default_org();
        let manager = manager_session_of(&hub, org).await;
        let raw = mint_manager_jwt_with(
            &config(),
            ah_rest_server::manager_consent::LOCAL_OWNER_SUBJECT,
            &tenant(org),
            &manager,
            Duration::from_secs(600),
        )
        .expect("mint the Manager's credential");
        let token = bearer_header(&raw);
        let installer = bearer_header(&bearer(org));

        // The origin registers its session, consenting to questions.
        let registration = DirectSessionRegistration {
            agent: Some("claude-code".to_string()),
            manager: Some(ManagerRequest {
                auto_answer: vec![ah_domain_types::AutoAnswerCategory::Questions],
                ..ManagerRequest::default()
            }),
            ..DirectSessionRegistration::bare(SessionStatus::Running)
        };
        let response = hub
            .client
            .put(hub.url(&format!("/sessions/{SESSION}/direct")))
            .header(reqwest::header::AUTHORIZATION, &installer)
            .header(DIRECT_SESSION_ORIGIN_HEADER, ORIGIN)
            .json(&registration)
            .send()
            .await
            .expect("register the direct session");
        assert!(
            response.status().is_success(),
            "premise: the direct session registers: {}",
            response.status()
        );
        park(&hub, SESSION, false).await;
        let item = inbox_item_of(&hub, &raw, SESSION, "blocked_question").await["id"]
            .as_str()
            .expect("the item's id")
            .to_string();

        // The origin's reverse stream: every claim request it is sent is
        // reported and answered as the origin's own lease.
        let (seen_tx, mut seen) = tokio::sync::mpsc::unbounded_channel::<DaemonChannelRequest>();
        let mut stream = hub
            .client
            .get(hub.url("/daemon-channel"))
            .header(reqwest::header::AUTHORIZATION, &installer)
            .header(DIRECT_SESSION_ORIGIN_HEADER, ORIGIN)
            .send()
            .await
            .expect("open the reverse stream");
        assert!(stream.status().is_success(), "premise: the stream opens");
        let answers = hub.client.clone();
        let answer_url = hub.url("/daemon-channel");
        let origin_auth = installer.clone();
        let origin = tokio::spawn(async move {
            let mut buffer = String::new();
            while let Ok(Some(chunk)) = stream.chunk().await {
                buffer.push_str(&String::from_utf8_lossy(&chunk));
                while let Some(end) = buffer.find("\n\n") {
                    let frame: String = buffer.drain(..end + 2).collect();
                    let is_request = frame
                        .lines()
                        .any(|line| line == format!("event: {DAEMON_CHANNEL_REQUEST_EVENT}"));
                    let data: String = frame
                        .lines()
                        .filter_map(|line| line.strip_prefix("data:"))
                        .map(str::trim_start)
                        .collect();
                    if !is_request {
                        continue;
                    }
                    let Ok(request) = serde_json::from_str::<DaemonChannelRequest>(&data) else {
                        continue;
                    };
                    let answer = match &request {
                        DaemonChannelRequest::ClaimItem { id, claimant, .. } => Some((
                            id.clone(),
                            DaemonDiffAnswer {
                                status: 200,
                                body: json!({
                                    "claimant": claimant,
                                    "expiresAt": "2099-01-01T00:00:00Z",
                                }),
                            },
                        )),
                        DaemonChannelRequest::ReleaseClaim { id, .. } => Some((
                            id.clone(),
                            DaemonDiffAnswer {
                                status: 204,
                                body: Value::Null,
                            },
                        )),
                        _ => None,
                    };
                    let _ = seen_tx.send(request);
                    if let Some((id, answer)) = answer {
                        let _ = answers
                            .post(format!("{answer_url}/{id}"))
                            .header(reqwest::header::AUTHORIZATION, &origin_auth)
                            .header(DIRECT_SESSION_ORIGIN_HEADER, ORIGIN)
                            .json(&answer)
                            .send()
                            .await;
                    }
                }
            }
        });
        let mut f = Findings::default();

        let (status, body) = claim_with(&hub, &token, &item, None).await;
        f.check(
            status == 200 && body["claimant"] == manager.as_str(),
            || format!("the relayed claim is {status}, wanted 200 under {manager}: {body}"),
        );
        let relayed = tokio::time::timeout(DUE, seen.recv()).await.ok().flatten();
        f.check(
            matches!(
                &relayed,
                Some(DaemonChannelRequest::ClaimItem { claimant, item_id, session_id, .. })
                    if *claimant == manager && *item_id == item && session_id == SESSION
            ),
            || format!("the origin was sent {relayed:?}, not a claim under {manager}"),
        );
        f.check(hub_holder(&hub, &item).is_none(), || {
            format!(
                "the hub keeps a claim of its own: {:?}",
                hub_holder(&hub, &item)
            )
        });

        let (status, body) = release_with(&hub, &token, &item, None).await;
        f.check(status == 204, || {
            format!("the relayed release is {status}: {body}")
        });
        let relayed = tokio::time::timeout(DUE, seen.recv()).await.ok().flatten();
        f.check(
            matches!(
                &relayed,
                Some(DaemonChannelRequest::ReleaseClaim { claimant, .. }) if *claimant == manager
            ),
            || format!("the origin was sent {relayed:?}, not a release under {manager}"),
        );
        f.check(
            tokio::time::timeout(Duration::from_millis(500), seen.recv()).await.is_err(),
            || "the origin was sent more than one claim and one release".to_string(),
        );
        origin.abort();
        f.finish();
    });
}

/// q7 (approved 2026-12-10). A Manager's claim on an `async_feedback` item,
/// a feedback request its session sent and kept working past, needs that
/// session's consent to `feedback` (or `all`); `questions` alone, and no
/// consent, are refused `403` naming consent and leave the item unclaimed. A
/// release needs no consent.
///
/// Mutation: map `AsyncFeedback` to no act in `act_for_item` (a person's
/// decision, as before q7) and the `feedback` and `all` rows go red; map it to
/// `AnswerQuestion` and the `questions` row does.
#[test]
fn a_manager_claim_on_an_async_feedback_item_needs_feedback() {
    run_large("manager-claim-async-feedback", || async {
        let hub = hub().await;
        let manager = manager_session_of(&hub, ORG_A).await;
        let token = bearer_header(&manager_token(ORG_A, &manager));
        let mut f = Findings::default();
        for (consent, want) in [
            (None, false),
            (Some(&["questions"][..]), false),
            (Some(&["feedback"][..]), true),
            (Some(&["all"][..]), true),
        ] {
            let target = target(&hub, ORG_A, consent).await;
            let (status, body) = hub
                .post(
                    ORG_A,
                    &format!("/tasks/{}/feedback", target.task),
                    &json!({
                        "type": "question",
                        "question": "Which plan?",
                        "sessionId": target.session,
                    }),
                )
                .await;
            assert!(allowed(status), "raise a request: {status} {body}");
            let (status, inbox) = hub.get(ORG_A, "/inbox").await;
            assert!(allowed(status), "read the inbox: {status} {inbox}");
            let item = inbox["items"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|item| {
                    item["kind"] == "async_feedback" && item["session"]["id"] == target.session
                })
                .and_then(|item| item["id"].as_str())
                .unwrap_or_else(|| panic!("the request's async_feedback item: {inbox}"))
                .to_string();
            let (status, body) = claim_with(&hub, &token, &item, None).await;
            if want {
                f.check(
                    status == 200 && body["claimant"] == manager.as_str(),
                    || format!("consent {consent:?}: the claim is {status}: {body}"),
                );
            } else {
                f.check(
                    status == 403 && body.to_string().contains("consent"),
                    || format!("consent {consent:?}: the claim is {status}, not a 403 naming consent: {body}"),
                );
                f.check(hub_holder(&hub, &item).is_none(), || {
                    format!(
                        "consent {consent:?}: the refused claim left {:?}",
                        hub_holder(&hub, &item)
                    )
                });
            }
            let (status, body) = release_with(&hub, &token, &item, None).await;
            f.check(status == 204 && hub_holder(&hub, &item).is_none(), || {
                format!("consent {consent:?}: the release is {status}: {body}")
            });
        }
        f.finish();
    });
}

/// q7 (approved 2026-12-10). A feedback request that names no session (a
/// human-response wait's) is opted in by the default auto-answer set of the
/// user who created its task. Unset, that set is `questions`, `permissions`,
/// `feedback` and `continue`, so the Manager may claim its item
/// (`feedback:<requestId>`) and answer it; a token naming a session that is
/// not a Manager's may not. Once the user narrows the set to `questions`, the
/// Manager's claim and answer are refused `403` naming consent, and the
/// item is the operator's alone: another caller's claim on it is `404`, as
/// for an `unreviewed_note`. The user's `PUT` of a value that is not a
/// category is `400`.
///
/// The request is written to the hub's store, as the server's own wait
/// operation writes one: raising it through a workflow's wait would need a
/// workflow run, which is not what this test is about.
///
/// Mutation: keep the flat `403` for a request with no session and the first
/// claim and answer go red; ignore the set and the narrowed ones do; skip
/// the Manager-session check and the worker's token is let through; list a
/// `feedback:` item as never waiting and another caller's claim on a covered
/// one goes red.
#[test]
fn a_request_with_no_session_is_answered_under_the_creators_default_set() {
    run_large("manager-answer-sessionless", || async {
        // The user's preferences go to the hub's own directory, not the crate.
        let hub = Hub::start(HubSpec {
            recordings: true,
            ..HubSpec::new(Shape::MultiTenant)
        })
        .await;
        let manager = manager_session_of(&hub, ORG_A).await;
        let token = manager_token(ORG_A, &manager);
        let installer = bearer(ORG_A);
        let mut f = Findings::default();
        let target = target(&hub, ORG_A, Some(&["all"])).await;
        let db = hub.harness.as_ref().expect("an in-process hub").db.clone();
        let raise = |question: &'static str| {
            let db = db.clone();
            let task = target.task.clone();
            async move {
                ah_local_db::FeedbackRequestStore::for_database(&db, &tenant(ORG_A))
                    .create(&ah_local_db::CreateFeedbackRequestParams {
                        task_id: task,
                        feedback_type: ah_local_db::FeedbackType::Question,
                        question: question.to_string(),
                        options: None,
                        attachments: None,
                        context: None,
                        session_id: None,
                        content_dir: None,
                        timeout: None,
                        expires_at: None,
                        origin: None,
                        questions: None,
                    })
                    .await
                    .expect("raise a request with no session")
                    .id
                    .0
            }
        };
        let answer = |fid: i64| {
            let path = format!("/tasks/{}/feedback/{fid}/respond", target.task);
            (path, json!({ "response": { "text": "Approved." } }))
        };

        let claim = |fid: i64| format!("/inbox/items/feedback:{fid}/claim");

        // The creator set nothing: the default lets the Manager claim and answer.
        let fid = raise("Approve the release?").await;
        let (status, response) = send(&hub, &token, Method::POST, &claim(fid), &json!({})).await;
        f.check(status == 200, || {
            format!("unset default set: the Manager's claim is {status}: {response}")
        });
        let (path, body) = answer(fid);
        let (status, response) = send(&hub, &token, Method::POST, &path, &body).await;
        f.check(allowed(status), || {
            format!("unset default set: the Manager's answer is {status}: {response}")
        });

        // While the set covers it, the item is claimed as any item: by another
        // caller too. (The control for the `404` below, which an item that
        // never waits would also answer.)
        let fid = raise("Approve the migration?").await;
        let (status, response) = send(
            &hub,
            &installer,
            Method::POST,
            &claim(fid),
            &json!({ "claimant": "another-manager" }),
        )
        .await;
        f.check(status == 200, || {
            format!("unset default set: another caller's claim is {status}, not 200: {response}")
        });

        // A token naming a session that is not a Manager's is no Manager.
        let worker = manager_token(ORG_A, &target.session);
        let (path, body) = answer(raise("Approve the rollback?").await);
        let (status, response) = send(&hub, &worker, Method::POST, &path, &body).await;
        f.check(status == 403, || {
            format!(
                "a worker session's token answered a request with no session: {status}: {response}"
            )
        });

        // A value that is not a category is refused, naming it.
        let (status, response) = send(
            &hub,
            &installer,
            Method::PUT,
            "/user/preferences",
            &json!({ "manager_default_auto_answer": ["feedbak"] }),
        )
        .await;
        f.check(
            status == 400 && response.to_string().contains("feedbak"),
            || format!("a typo in the set is {status}, not a 400 naming it: {response}"),
        );

        // Narrowed to `questions`: the Manager may not answer.
        let (status, response) = send(
            &hub,
            &installer,
            Method::PUT,
            "/user/preferences",
            &json!({ "manager_default_auto_answer": ["questions"] }),
        )
        .await;
        f.check(allowed(status), || {
            format!("set the default set: {status}: {response}")
        });
        let fid = raise("Approve the hotfix?").await;
        let (status, response) = send(&hub, &token, Method::POST, &claim(fid), &json!({})).await;
        f.check(status == 403 && response.to_string().contains("consent"), || {
            format!("narrowed set: the Manager's claim is {status}, not a 403 naming consent: {response}")
        });
        let (status, response) = send(
            &hub,
            &installer,
            Method::POST,
            &claim(fid),
            &json!({ "claimant": "another-manager" }),
        )
        .await;
        f.check(status == 404, || {
            format!("narrowed set: another caller's claim is {status}, not 404: {response}")
        });
        let (path, body) = answer(fid);
        let (status, response) = send(&hub, &token, Method::POST, &path, &body).await;
        f.check(status == 403 && response.to_string().contains("consent"), || {
            format!("narrowed set: the Manager's answer is {status}, not a 403 naming consent: {response}")
        });
        f.finish();
    });
}
