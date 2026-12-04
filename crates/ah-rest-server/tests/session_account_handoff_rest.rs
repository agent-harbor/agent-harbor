// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros.
#![allow(clippy::disallowed_methods)]

//! `GET /api/v1/sessions/{id}/account-handoff` (FM2 Spec Changes record 17;
//! `specs/Persistent-Agents.md` § Seeding a session, "A seeded parent's
//! history exposure"; `specs/REST-Service/API.md`).
//!
//! A seed whose parent is on another server reads the parent's account
//! handoff from that server: the `SwitchOsAccountHandoff` a leadership
//! migration carries, built by the same server code
//! (`ah_rest_server::switch_os::recorded_account_handoff`) from the session's
//! record, with its history-exposed repositories and governing data sources.
//! The read is authorized as reading that session's AHR is
//! (`GET /api/v1/sessions/{id}/recording?format=ahr`): wherever the AHR read
//! is refused, so is this one.
//!
//! The hub is the in-process multi-tenant hub of the Manager tests
//! (`common/manager_hub.rs`): the production server and router over a real
//! database, with tenant JWTs. Its runtime backend is the harness's
//! `TestTaskController`, which runs no agent; nothing here needs one, because
//! what is read is the session's durable row. Nothing else stands in.

mod common;
#[path = "common/manager_hub.rs"]
mod manager_hub;

use std::time::Duration;

use ah_domain_types::{AccountLineageReason, DataSourceGovernance, SessionAccountAffinity};
use ah_local_db::{SessionStore, TenantContext, TenantId};
use ah_rest_api_contract::SwitchOsAccountHandoff;
use ah_rest_server::ServerConfig;
use ah_rest_server::manager_consent::{
    MANAGER_TOKEN_REFUSAL, manager_token_may_call, mint_manager_jwt_with,
};
use ah_rest_server::switch_os::recorded_account_handoff;
use manager_hub::{Findings, Hub, HubSpec, JWT_SECRET, Shape, bearer, manager_choice, run_large};
use reqwest::Method;
use serde_json::{Value, json};

const ORG_A: &str = "11111111-1111-4111-8111-111111111111";
const ORG_B: &str = "22222222-2222-4222-8222-222222222222";

fn tenant(org: &str) -> TenantContext {
    TenantContext::new(TenantId::new(org).expect("a tenant id"))
}

/// A token carrying the Manager claim of `ORG_A`. The claim is what the
/// tenant middleware's deny-by-default rule reads; the session it names need
/// not be a running Manager for that rule.
fn manager_token() -> String {
    mint_manager_jwt_with(
        &ServerConfig {
            jwt_secret: Some(JWT_SECRET.to_string()),
            ..ServerConfig::default()
        },
        &format!("installer-of-{ORG_A}"),
        &tenant(ORG_A),
        "fm2-r17-manager-session",
        Duration::from_secs(600),
    )
    .expect("mint the Manager's credential")
}

/// An ordinary worker session of `org`.
async fn worker_of(hub: &Hub, org: &str) -> String {
    let choice = manager_choice();
    let request = json!({
        "prompt": "a parent to seed from",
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
    body["session_ids"][0].as_str().expect("a session id").to_string()
}

/// The affinity the parent's row holds: an account, two repositories and a
/// data source in its history.
fn parent_affinity() -> SessionAccountAffinity {
    let mut affinity = SessionAccountAffinity {
        effective_allowed_providers: Some(vec!["anthropic".to_string()]),
        effective_allowed_accounts: Some(vec!["work".to_string()]),
        history_exposed_repositories: vec!["repo-a".to_string(), "repo-b".to_string()],
        governing_data_sources: vec![DataSourceGovernance {
            source: "directory:finance".to_string(),
            allowed_providers: None,
            allowed_accounts: Some(vec!["work".to_string()]),
        }],
        ..SessionAccountAffinity::default()
    };
    affinity.bind(
        "work",
        Some("anthropic".to_string()),
        AccountLineageReason::Initial,
        1,
    );
    affinity
}

/// `GET path` with `authorization` (`None`: no credential).
async fn get(hub: &Hub, authorization: Option<&str>, path: &str) -> (u16, String) {
    let mut request = hub.client.get(hub.url(path)).timeout(Duration::from_secs(10));
    if let Some(token) = authorization {
        request = request.bearer_auth(token);
    }
    let response = request.send().await.unwrap_or_else(|error| panic!("GET {path}: {error}"));
    let status = response.status().as_u16();
    (status, response.text().await.unwrap_or_default())
}

fn ahr_path(session: &str) -> String {
    format!("/sessions/{session}/recording?format=ahr")
}

fn handoff_path(session: &str) -> String {
    format!("/sessions/{session}/account-handoff")
}

/// The route answers the handoff `recorded_account_handoff` builds from the
/// session's row, the one a `switch-os` migration plans its account from,
/// with the history-exposed repositories and governing data sources; and it
/// is refused wherever the session's AHR download is refused: another
/// tenant's session and an unknown one (`404`), a Manager token (the
/// deny-by-default rule's `403`) and no credential (`401`).
///
/// Mutation: serve the session view's `accountAffinity` (account only), or
/// drop the tenant check, and this goes red.
#[test]
fn the_account_handoff_read_is_the_migration_handoff_authorized_as_the_ahr() {
    run_large("session-account-handoff", || async {
        let hub = Hub::start(HubSpec::new(Shape::MultiTenant)).await;
        let session = worker_of(&hub, ORG_A).await;
        let db = hub.harness.as_ref().expect("an in-process hub").db.clone();
        let affinity = parent_affinity();
        assert!(
            SessionStore::new(db.pool(), &tenant(ORG_A))
                .record_account_affinity(&session, &affinity)
                .await
                .expect("record the parent's affinity"),
            "the worker has a row in its tenant"
        );
        let recorded = recorded_account_handoff(db.pool(), &tenant(ORG_A), &session)
            .await
            .expect("the migration's handoff");
        assert_eq!(recorded, SwitchOsAccountHandoff::from_affinity(&affinity));

        let mut f = Findings::default();

        // The tenant's own read: the migration's handoff, field for field.
        let owner = bearer(ORG_A);
        let (status, body) = get(&hub, Some(&owner), &handoff_path(&session)).await;
        f.check(status == 200, || {
            format!("the owner's account-handoff read answered {status}: {body}")
        });
        if status == 200 {
            let served: Value = serde_json::from_str(&body).expect("handoff JSON");
            f.check(
                served == serde_json::to_value(&recorded).expect("JSON"),
                || format!("the served handoff is not the migration's: {served} vs {recorded:?}"),
            );
            let decoded: SwitchOsAccountHandoff =
                serde_json::from_value(served.clone()).expect("a SwitchOsAccountHandoff");
            f.check(
                decoded.history_exposed_repositories == ["repo-a", "repo-b"],
                || format!("history-exposed repositories missing: {served}"),
            );
            f.check(
                decoded.governing_data_sources == affinity.governing_data_sources,
                || format!("governing data sources missing: {served}"),
            );
            f.check(
                decoded.associated_account.as_deref() == Some("work"),
                || format!("account missing: {served}"),
            );
        }

        // Refused exactly where the AHR read is refused.
        let manager = manager_token();
        let other_tenant = bearer(ORG_B);
        let unknown = "00000000-0000-4000-8000-0000000000ff";
        let cases: [(&str, Option<&str>, &str, u16); 4] = [
            (
                "another tenant's session",
                Some(&other_tenant),
                &session,
                404,
            ),
            ("an unknown session", Some(&owner), unknown, 404),
            ("a Manager token", Some(&manager), &session, 403),
            ("no credential", None, &session, 401),
        ];
        for (case, token, target, want) in cases {
            let (ahr_status, ahr_body) = get(&hub, token, &ahr_path(target)).await;
            let (status, body) = get(&hub, token, &handoff_path(target)).await;
            f.check(ahr_status == want, || {
                format!("{case}: the AHR read answered {ahr_status}, not {want}: {ahr_body}")
            });
            f.check(status == ahr_status, || {
                format!(
                    "{case}: the account-handoff read answered {status}, the AHR read \
                     {ahr_status}: {body}"
                )
            });
            if want == 403 {
                f.check(body.contains(MANAGER_TOKEN_REFUSAL), || {
                    format!("{case}: not the Manager rule's refusal: {body}")
                });
            }
        }
        f.check(
            !manager_token_may_call(&Method::GET, &format!("/api/v1{}", handoff_path("s-1"))),
            || "the account-handoff read is on the Manager token's allowlist".to_string(),
        );
        f.finish();
    });
}
