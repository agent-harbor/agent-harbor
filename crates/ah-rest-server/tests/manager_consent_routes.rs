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
            Route::Answer | Route::TaskAnswer => ActKind::AnswerQuestion,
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
/// `questions` takes an answer and refuses a permission decision (and a bare
/// prompt is allowed: it consented to something); `all` allows everything.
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
            (&["all"][..], "all"),
        ] {
            let target = target(&hub, ORG_A, Some(consent)).await;
            for route in ROUTES {
                let want = match route.kind() {
                    ActKind::Prompt => true,
                    ActKind::AnswerQuestion => label == "questions" || label == "all",
                    ActKind::DecidePermission => label == "permissions" || label == "all",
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
    }
    for kind in [
        ActKind::Prompt,
        ActKind::AnswerQuestion,
        ActKind::DecidePermission,
    ] {
        assert!(!consent_permits(None, kind), "no block, {kind:?}");
        let empty = ManagerRequest::default();
        assert!(!consent_permits(Some(&empty), kind), "empty set, {kind:?}");
    }
}
