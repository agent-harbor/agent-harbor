// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros.
#![allow(clippy::disallowed_methods)]

//! A Manager fork replies on a hosted hub, and only a Manager does
//! (`issues/2026-11-26-a-manager-fork-cannot-reply-on-a-hosted-hub-and-the-manager-marker-is-spoofable.org`;
//! FM22; operator decision 2026-11-26, "approved 2026-11-26 by operator,
//! relayed by fm-mgr": option 1).
//!
//! A session is the Manager's when its execution contract's caller kind is
//! `manager` (written only by the server's Manager launch), never when its
//! task carries the `ah.manager.role` label, which any task launch can set.
//! The route layer checks it on every Manager route; on a multi-tenant hub the
//! tenant and team are the session's own, and the routes that read the one
//! hub-wide AREQ ledger (`/areqs`, `/areqs/{key}`, `/active-branches`,
//! `/initiatives`) are refused to a session token until the ledger is
//! tenant-scoped (FM25).
//!
//! The hub is the production hosted server on the real ephemeral PostgreSQL
//! (`common/hosted_pg_hub.rs`), as in `manager_multi_tenant.rs`; the Manager
//! sessions are the ones the server launches for a conversation turn, so their
//! contracts are the ones admission wrote. The token of a session is minted
//! with the deployment's key, as the executor mints it.

mod common;
#[path = "common/hosted_pg_hub.rs"]
mod hosted_pg_hub;
#[path = "common/manager_hub.rs"]
mod manager_hub;

use ah_rest_server::manager_session::MANAGER_ROLE_LABEL;
use ah_rest_server::sdk_auth::{SdkTokenIssuer, SdkTokenKey};
use manager_hub::{DUE, Findings, Hub, HubSpec, Shape, default_org, manager_choice, run_large};
use reqwest::Method;
use serde_json::{Value, json};

/// A request as a session: its capability token, nothing else.
async fn as_session(
    hub: &Hub,
    token: &str,
    method: Method,
    path: &str,
    body: Option<&Value>,
) -> (u16, Value) {
    let mut request = hub
        .client
        .request(method.clone(), hub.url(path))
        .header("authorization", format!("AhSessionToken {token}"));
    if let Some(body) = body {
        request = request.json(body);
    }
    let response = request
        .send()
        .await
        .unwrap_or_else(|error| panic!("{method} {path} as a session: {error}"));
    let status = response.status().as_u16();
    let text = response.text().await.unwrap_or_default();
    let body = serde_json::from_str(&text).unwrap_or(Value::String(text));
    (status, body)
}

/// Every route a session token may reach on the Manager's behalf
/// (`data_auth::is_session_manager_route`), for the conversation `id`.
fn manager_routes(id: &str) -> Vec<(Method, String, Option<Value>)> {
    vec![
        (Method::GET, "/manager/conversations".into(), None),
        (
            Method::POST,
            "/manager/conversations".into(),
            Some(json!({ "message": "a conversation started by a session" })),
        ),
        (Method::GET, format!("/manager/conversations/{id}"), None),
        (
            Method::GET,
            format!("/manager/conversations/{id}/turns"),
            None,
        ),
        (
            Method::POST,
            format!("/manager/conversations/{id}/turns"),
            Some(json!({ "text": "a turn posted by a session" })),
        ),
        (
            Method::POST,
            format!("/manager/conversations/{id}/settle"),
            Some(json!({})),
        ),
        (
            Method::POST,
            format!("/manager/conversations/{id}/reopen"),
            None,
        ),
        (Method::GET, "/areqs".into(), None),
        (Method::GET, "/areqs/product:P-AREQ1".into(), None),
        (Method::GET, "/active-branches".into(), None),
        (Method::GET, "/initiatives".into(), None),
    ]
}

/// The routes that read the hub-wide AREQ ledger.
fn ledger_routes() -> Vec<&'static str> {
    vec![
        "/areqs",
        "/areqs/product:P-AREQ1",
        "/active-branches",
        "/initiatives",
    ]
}

fn hosted_issuer() -> SdkTokenIssuer {
    SdkTokenIssuer::from_key(
        &SdkTokenKey::from_bytes(&hosted_pg_hub::SDK_TOKEN_KEY).expect("a 32-byte key"),
    )
}

/// A task of `org` that carries the Manager's role label but is an ordinary
/// launch (contract caller `manual`); the session id of its session, and a
/// guard that the session is live, so a refusal is the Manager check's and
/// not the token's end of life.
async fn labelled_worker(hub: &Hub, org: &str) -> String {
    let choice = manager_choice();
    let (status, body) = hub
        .post(
            org,
            "/tasks",
            &json!({
                "prompt": "an ordinary worker that carries the Manager's label",
                "repo": { "mode": "none" },
                "runtime": { "type": "local" },
                "output": { "format": "text", "flavor": "native" },
                "labels": { MANAGER_ROLE_LABEL: "evaluation" },
                "agents": [{
                    "agent": { "software": choice.agent },
                    "model": choice.model.clone().unwrap_or_default(),
                }],
            }),
        )
        .await;
    assert!(
        (200..300).contains(&status),
        "the labelled worker of {org} was refused ({status}): {body}"
    );
    let session = body["session_ids"][0]
        .as_str()
        .unwrap_or_else(|| panic!("the worker's session: {body}"))
        .to_string();
    assert_live(hub, org, &session).await;
    session
}

async fn assert_live(hub: &Hub, org: &str, session: &str) {
    let (status, body) = hub.get(org, &format!("/sessions/{session}")).await;
    assert_eq!(status, 200, "read session {session}: {body}");
    let state = body["status"].as_str().unwrap_or_default();
    assert!(
        !matches!(state, "completed" | "failed" | "cancelled" | "stopped"),
        "vacuity: session {session} must be live for its token to reach the route; it is {state}: {body}"
    );
}

/// The id of the Manager session `org` has after `message` started a
/// conversation, with that conversation's id.
async fn manager_session_of(hub: &Hub, org: &str, message: &str) -> (String, String) {
    let conversation = hub.start_conversation(org, message).await;
    let sessions = hub.manager_sessions_within(org, 1, DUE).await;
    let session = sessions
        .iter()
        .find(|s| s["task"]["prompt"].as_str().is_some_and(|p| p.contains(message)))
        .or(sessions.first())
        .unwrap_or_else(|| panic!("{org} has no Manager session after its conversation turn"));
    let id = session["id"].as_str().expect("a session id").to_string();
    assert_live(hub, org, &id).await;
    (id, conversation)
}

/// Check that a worker's token acts nowhere as the Manager: it is refused
/// (403) on every Manager route but the ones any session asks the Manager
/// on (`ah manager ask`, FM28; `specs/REST-Service/API.md` § `POST
/// /api/v1/manager/conversations`, "A session asks"). There the Manager's
/// conversation is 404 to it, and what it starts is its own `agent`
/// conversation, never one the Manager starts.
async fn refused_everywhere(
    hub: &Hub,
    token: &str,
    conversation: &str,
    who: &str,
    f: &mut Findings,
) {
    for (method, path, body) in manager_routes(conversation) {
        let (status, response) = as_session(hub, token, method.clone(), &path, body.as_ref()).await;
        let starts = method == Method::POST && path == "/manager/conversations";
        let asks = !path.ends_with("/settle")
            && !path.ends_with("/reopen")
            && path.starts_with("/manager/conversations/");
        if starts {
            f.check(status == 201 && response["origin"] == "agent", || {
                format!("{who}: {method} {path} is not the worker's own agent conversation: {status} {response}")
            });
        } else if asks {
            f.check(status == 404, || {
                format!("{who}: {method} {path} is {status}, not 404: {response}")
            });
        } else {
            f.check(status == 403, || {
                format!("{who}: {method} {path} is {status}, not 403: {response}")
            });
        }
    }
}

/// A session whose task carries `ah.manager.role` but whose contract does not
/// name the Manager as its caller acts nowhere as the Manager, on a hosted
/// hub and on a single-user one: refused on every Manager route but the
/// ones any session asks on, where it reaches only its own conversations.
///
/// Mutation: test the label instead of the contract and this goes red.
#[test]
fn a_worker_carrying_the_manager_label_is_refused() {
    run_large("manager-fork-label-pg", || async {
        let mut findings = Findings::default();
        {
            let (hub, tenants) = hosted_pg_hub::start(1, true).await;
            let org = &tenants[0].org_id;
            let issuer = hosted_issuer();
            let (manager, conversation) =
                manager_session_of(&hub, org, "a question for the Manager").await;
            let worker = labelled_worker(&hub, org).await;
            let worker_token = issuer.mint_session_capability_token(&worker, &[]).unwrap();
            refused_everywhere(
                &hub,
                &worker_token,
                &conversation,
                "hosted worker",
                &mut findings,
            )
            .await;
            // The negative control: the Manager's own token reads the conversation.
            let manager_token = issuer.mint_session_capability_token(&manager, &[]).unwrap();
            let (status, body) = as_session(
                &hub,
                &manager_token,
                Method::GET,
                &format!("/manager/conversations/{conversation}"),
                None,
            )
            .await;
            findings.check(status == 200, || {
                format!("the hosted Manager cannot read its conversation: {status} {body}")
            });
        }

        let hub = Hub::start(HubSpec::new(Shape::SingleUser)).await;
        let org = default_org();
        let issuer = hub.harness.as_ref().expect("an in-process hub").sdk_tokens.clone();
        let (manager, conversation) =
            manager_session_of(&hub, org, "a question for the Manager").await;
        let worker = labelled_worker(&hub, org).await;
        let worker_token = issuer.mint_session_capability_token(&worker, &[]).unwrap();
        refused_everywhere(
            &hub,
            &worker_token,
            &conversation,
            "single-user worker",
            &mut findings,
        )
        .await;
        let manager_token = issuer.mint_session_capability_token(&manager, &[]).unwrap();
        let (status, body) = as_session(
            &hub,
            &manager_token,
            Method::GET,
            &format!("/manager/conversations/{conversation}"),
            None,
        )
        .await;
        findings.check(status == 200, || {
            format!("the single-user Manager cannot read its conversation: {status} {body}")
        });
        findings.finish();
    });
}

/// A Manager session of tenant A records a Manager-authored turn in A's
/// conversation and cannot reach tenant B's: 404 on its id, and B's
/// conversation is not in A's listing.
///
/// Mutation: take the tenant from the default context and this goes red.
#[test]
fn a_manager_session_of_tenant_a_cannot_read_tenant_b() {
    run_large("manager-fork-tenants-pg", || async {
        let (hub, tenants) = hosted_pg_hub::start(2, true).await;
        let tenant_a = tenants[0].org_id.clone();
        let tenant_b = tenants[1].org_id.clone();
        let mut findings = Findings::default();
        let issuer = hosted_issuer();
        let (session_a, _) = manager_session_of(&hub, &tenant_a, "ALPHA: where are we?").await;
        let token_a = issuer.mint_session_capability_token(&session_a, &[]).unwrap();
        let conversation_b = hub.start_conversation(&tenant_b, "BRAVO: what blocks us?").await;

        // The Manager of A starts a conversation of its own and posts into it.
        let (status, started) = as_session(
            &hub,
            &token_a,
            Method::POST,
            "/manager/conversations",
            Some(&json!({ "message": "The release failed", "title": "Release" })),
        )
        .await;
        findings.check(status == 201, || {
            format!("A's Manager cannot start one: {status} {started}")
        });
        let own = started["id"].as_str().unwrap_or_default().to_string();
        findings.check(started["turns"][0]["author"] == "manager", || {
            format!("A's Manager's first turn is not a Manager turn: {started}")
        });
        let (status, posted) = as_session(
            &hub,
            &token_a,
            Method::POST,
            &format!("/manager/conversations/{own}/turns"),
            Some(&json!({ "text": "On FM22.", "author": "manager" })),
        )
        .await;
        findings.check(status == 201, || {
            format!("A's Manager cannot post a turn: {status} {posted}")
        });
        // A's operator sees it, authored by the Manager, from the session.
        let (status, turns) =
            hub.get(&tenant_a, &format!("/manager/conversations/{own}/turns")).await;
        let items = turns["items"].as_array().cloned().unwrap_or_default();
        findings.check(
            status == 200
                && items.iter().any(|t| {
                    t["author"] == "manager"
                        && t["text"] == "On FM22."
                        && t["forkSessionId"] == session_a.as_str()
                }),
            || format!("A's operator does not see the Manager-authored turn: {status} {turns}"),
        );
        // B's operator does not see A's conversation at all.
        let (status, _) = hub.get(&tenant_b, &format!("/manager/conversations/{own}")).await;
        findings.check(status == 404, || {
            format!("tenant B reads A's conversation: {status}")
        });

        // A's Manager session on B's conversation: 404 on every conversation route.
        for (method, path, body) in [
            (
                Method::GET,
                format!("/manager/conversations/{conversation_b}"),
                None,
            ),
            (
                Method::GET,
                format!("/manager/conversations/{conversation_b}/turns"),
                None,
            ),
            (
                Method::POST,
                format!("/manager/conversations/{conversation_b}/turns"),
                Some(json!({ "text": "a turn in somebody else's conversation" })),
            ),
            (
                Method::POST,
                format!("/manager/conversations/{conversation_b}/settle"),
                Some(json!({})),
            ),
            (
                Method::POST,
                format!("/manager/conversations/{conversation_b}/reopen"),
                None,
            ),
        ] {
            let (status, body) =
                as_session(&hub, &token_a, method.clone(), &path, body.as_ref()).await;
            findings.check(status == 404, || {
                format!("A's Manager: {method} {path} is {status}, not 404: {body}")
            });
        }
        let (status, listing) = as_session(
            &hub,
            &token_a,
            Method::GET,
            "/manager/conversations?state=all",
            None,
        )
        .await;
        let ids: Vec<&str> = listing["items"]
            .as_array()
            .map(|items| items.iter().filter_map(|i| i["id"].as_str()).collect())
            .unwrap_or_default();
        findings.check(status == 200 && ids.contains(&own.as_str()), || {
            format!("A's Manager does not list its own conversation: {status} {listing}")
        });
        findings.check(!ids.contains(&conversation_b.as_str()), || {
            format!("A's Manager lists B's conversation: {listing}")
        });
        // B's conversation is untouched.
        let (_, b_turns) = hub
            .get(
                &tenant_b,
                &format!("/manager/conversations/{conversation_b}/turns"),
            )
            .await;
        findings.check(
            b_turns["items"]
                .as_array()
                .is_none_or(|items| items.iter().all(|t| t["author"] != "manager")),
            || format!("a Manager turn landed in B's conversation: {b_turns}"),
        );
        findings.finish();
    });
}

/// The end-to-end reply on a hosted hub: the operator of a tenant asks, the
/// tenant's Manager session answers with its capability token
/// (`ah agent conversation reply`), the author and the fork come from the
/// token, and the operator reads the answer.
#[test]
fn a_manager_on_a_hosted_hub_can_reply() {
    run_large("manager-fork-reply-pg", || async {
        let (hub, tenants) = hosted_pg_hub::start(1, true).await;
        let org = &tenants[0].org_id;
        let (session, conversation) = manager_session_of(&hub, org, "REPLY-ME: status?").await;
        let token = hosted_issuer().mint_session_capability_token(&session, &[]).unwrap();
        let (status, reply) = as_session(
            &hub,
            &token,
            Method::POST,
            &format!("/manager/conversations/{conversation}/turns"),
            Some(&json!({ "text": "On FM22.", "author": "manager", "forkSessionId": "forged" })),
        )
        .await;
        assert_eq!(status, 201, "the hosted Manager's reply: {reply}");
        let (status, turns) =
            hub.get(org, &format!("/manager/conversations/{conversation}/turns")).await;
        assert_eq!(status, 200, "{turns}");
        let reply = turns["items"]
            .as_array()
            .and_then(|items| items.iter().find(|t| t["text"] == "On FM22."))
            .unwrap_or_else(|| panic!("the operator does not see the reply: {turns}"));
        assert_eq!(reply["author"], "manager", "{reply}");
        assert_eq!(
            reply["forkSessionId"],
            session.as_str(),
            "the fork is the token's session, not the body's: {reply}"
        );
    });
}

/// The AREQ ledger is one hub-wide file with no tenant filter (FM25): on a
/// multi-tenant hub its four routes are refused to a Manager's session token,
/// saying why, and a single-user hub still serves them.
///
/// Mutation: admit the ledger routes on a multi-tenant hub and this goes red.
#[test]
fn the_ledger_routes_are_refused_to_a_session_on_a_multi_tenant_hub() {
    run_large("manager-fork-ledger-pg", || async {
        let mut findings = Findings::default();
        {
            let (hub, tenants) = hosted_pg_hub::start(1, true).await;
            let org = &tenants[0].org_id;
            let (session, _) = manager_session_of(&hub, org, "a question for the Manager").await;
            let token = hosted_issuer().mint_session_capability_token(&session, &[]).unwrap();
            for path in ledger_routes() {
                let (status, body) = as_session(&hub, &token, Method::GET, path, None).await;
                findings.check(status == 403, || {
                    format!("hosted: GET {path} is {status}, not 403: {body}")
                });
                findings.check(body.to_string().contains("FM25"), || {
                    format!("hosted: GET {path} does not name FM25: {body}")
                });
            }
        }
        let hub = Hub::start(HubSpec::new(Shape::SingleUser)).await;
        let (session, _) =
            manager_session_of(&hub, default_org(), "a question for the Manager").await;
        let token = hub
            .harness
            .as_ref()
            .expect("an in-process hub")
            .sdk_tokens
            .mint_session_capability_token(&session, &[])
            .unwrap();
        for path in ledger_routes() {
            let (status, body) = as_session(&hub, &token, Method::GET, path, None).await;
            findings.check(status != 403 && status != 401, || {
                format!("single-user: GET {path} is refused ({status}): {body}")
            });
        }
        findings.finish();
    });
}

/// A single-user hub is unchanged: its Manager session replies.
#[test]
fn a_single_user_manager_session_still_replies() {
    run_large("manager-fork-reply-single-user", || async {
        let hub = Hub::start(HubSpec::new(Shape::SingleUser)).await;
        let org = default_org();
        let (session, conversation) = manager_session_of(&hub, org, "REPLY-ME: status?").await;
        let token = hub
            .harness
            .as_ref()
            .expect("an in-process hub")
            .sdk_tokens
            .mint_session_capability_token(&session, &[])
            .unwrap();
        let (status, reply) = as_session(
            &hub,
            &token,
            Method::POST,
            &format!("/manager/conversations/{conversation}/turns"),
            Some(&json!({ "text": "On FM22." })),
        )
        .await;
        assert_eq!(status, 201, "the single-user Manager's reply: {reply}");
        let (_, turns) =
            hub.get(org, &format!("/manager/conversations/{conversation}/turns")).await;
        let reply = turns["items"]
            .as_array()
            .and_then(|items| items.iter().find(|t| t["text"] == "On FM22."))
            .unwrap_or_else(|| panic!("the reply is not in the conversation: {turns}"));
        assert_eq!(reply["author"], "manager", "{reply}");
        assert_eq!(reply["forkSessionId"], session.as_str(), "{reply}");
    });
}
