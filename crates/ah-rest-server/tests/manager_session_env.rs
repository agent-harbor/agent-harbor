// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros.
#![allow(clippy::disallowed_methods)]

//! A Manager session's environment carries the credentials of the ordinary CLI
//! (FM23 step 2; `specs/Manager-Agent.md` FM-AREQ52; operator decision B38,
//! "approved 2026-11-26 by operator, relayed by fm-mgr": a short-lived,
//! owner-scoped Bearer JWT per Manager session, minted by the server and
//! handed to the session as `AH_JWT` with `AH_API_BASE_URL`).
//!
//! The Manager session is launched through the production path (a turn posted
//! to a Manager conversation: `FreshSpawnHost` -> `create_task_from_body` ->
//! `TaskLaunchOrigin` caller `manager`) on an in-process hub, single-user and
//! multi-tenant. The hub's runtime backend is `TestTaskController`, which runs
//! no agent and builds no environment, so the environment is read from a real
//! `TaskExecutor` over the hub's database
//! (`manager_credential_env_for_test`), which runs the very function a launch
//! and a relaunch run, over the session's stored execution contract.
//!
//! # Mocks
//!
//! The runtime backend is `TestTaskController` (no agent runs). The LLM is not
//! involved. Nothing else stands in: the token is validated by the hub's own
//! middleware on real HTTP requests.

mod common;
#[path = "common/hosted_pg_hub.rs"]
mod hosted_pg_hub;
#[path = "common/manager_hub.rs"]
mod manager_hub;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_local_db::{TenantContext, TenantId};
use ah_rest_server::ServerConfig;
use ah_rest_server::data_auth::SessionCapabilities;
use ah_rest_server::executor::TaskExecutor;
use ah_rest_server::manager_consent::{
    API_BASE_URL_ENV, MANAGER_JWT_ENV, MANAGER_TOKEN_REFUSAL, ManagerCredentials,
    mint_manager_jwt_with,
};
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode};
use manager_hub::{
    DUE, Findings, Hub, HubSpec, JWT_SECRET, Shape, bearer_as, default_org, manager_choice,
    run_large,
};
use serde_json::{Value, json};
use tracing_subscriber::fmt::MakeWriter;

const ORG_A: &str = "11111111-1111-4111-8111-111111111111";

/// Everything tracing wrote, so a test can look for what must never be there.
#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Captured {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}

struct CaptureWriter(Captured);

impl std::io::Write for CaptureWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        (self.0).0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for Captured {
    type Writer = CaptureWriter;
    fn make_writer(&'a self) -> Self::Writer {
        CaptureWriter(self.clone())
    }
}

/// Capture every log line of this process at trace level; the test binary's
/// only subscriber. Panics when another one is installed, because a capture
/// that sees nothing proves nothing.
fn capture_logs() -> Captured {
    let captured = Captured::default();
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer(captured.clone())
        .try_init()
        .expect("no other tracing subscriber is installed in this test process");
    captured
}

/// The executor of `hub`, as the daemon builds one: its capabilities carry the
/// Manager credentials the server mints (living as long as a session token),
/// reaching the hub at its own address.
fn executor_of(hub: &Hub) -> TaskExecutor {
    let harness = hub.harness.as_ref().expect("an in-process hub");
    let config = hub.server_config.as_ref().expect("the hub's configuration");
    TaskExecutor::new(
        Arc::clone(&harness.db),
        Arc::clone(&harness.session_store),
        None,
    )
    .with_session_capabilities(
        SessionCapabilities::new(Arc::clone(&harness.sdk_tokens), None).with_manager_credentials(
            ManagerCredentials::for_session_tokens(config, &harness.sdk_tokens)
                .with_api_base_url(hub.origin()),
        ),
    )
}

fn value_of<'a>(env: &'a [(String, String)], name: &str) -> Option<&'a str> {
    env.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str())
}

/// The claims of a token, verified against the hub's signing secret.
fn claims_of(token: &str) -> Value {
    let mut validation = Validation::new(Algorithm::HS256);
    validation.required_spec_claims = ["exp".to_string()].into();
    decode::<Value>(
        token,
        &DecodingKey::from_secret(JWT_SECRET.as_bytes()),
        &validation,
    )
    .unwrap_or_else(|error| panic!("the token does not verify against the hub's secret: {error}"))
    .claims
}

/// The owner of `org` the tests make its Manager's installer.
fn owner_of(org: &str) -> String {
    format!("owner-of-{org}")
}

/// A turn to the Manager as the holder of `bearer` (a multi-tenant hub).
async fn talk_as(hub: &Hub, bearer: &str) {
    let response = hub
        .client
        .post(hub.url("/manager/conversations"))
        .bearer_auth(bearer)
        .json(&json!({ "message": "a question for the Manager" }))
        .send()
        .await
        .expect("start a conversation");
    let status = response.status().as_u16();
    assert_eq!(
        status,
        201,
        "start a conversation: {:?}",
        response.text().await
    );
}

/// The id of the Manager session `org` has after a conversation turn.
async fn manager_session_of(hub: &Hub, org: &str) -> String {
    // On a multi-tenant hub the Manager's installer is an owner of the tenant:
    // its credential is owner-scoped.
    if hub
        .server_config
        .as_ref()
        .is_some_and(|config| config.deployment_mode == ah_rest_server::DeploymentMode::MultiTenant)
    {
        talk_as(hub, &bearer_as(org, &owner_of(org), "owner")).await;
    } else {
        hub.start_conversation(org, "a question for the Manager").await;
    }
    let sessions = hub.manager_sessions_within(org, 1, DUE).await;
    sessions
        .first()
        .unwrap_or_else(|| panic!("{org} has no Manager session after its conversation turn"))["id"]
        .as_str()
        .expect("a session id")
        .to_string()
}

/// An ordinary worker task of `org` (contract caller `manual`): its session.
async fn worker_session(hub: &Hub, org: &str) -> String {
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
        "the worker was refused ({status}): {body}"
    );
    body["session_ids"][0]
        .as_str()
        .unwrap_or_else(|| panic!("a session id: {body}"))
        .to_string()
}

/// `method path` with `token` as a Bearer, as the CLI sends it, at the origin
/// the session was told.
async fn with_token(hub: &Hub, origin: &str, token: &str, path: &str) -> (u16, String) {
    let response = hub
        .client
        .get(format!("{origin}/api/v1{path}"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap_or_else(|error| panic!("GET {path}: {error}"));
    (
        response.status().as_u16(),
        response.text().await.unwrap_or_default(),
    )
}

/// What a Manager session's launch environment must hold on `hub` for `org`:
/// a token the server accepts as a Bearer, that is the Manager session's own,
/// its installer's and its tenant's, that lives as long as a session token,
/// and the server's URL. `installer` is the `sub` it must name.
async fn check_manager_env(hub: &Hub, org: &str, installer: &str, findings: &mut Findings) {
    let manager = manager_session_of(hub, org).await;
    let executor = executor_of(hub);
    let env = executor
        .manager_credential_env_for_test(org, &manager)
        .await
        .expect("read the Manager session's environment");
    let label = format!("{org} ({installer})");
    let (Some(token), Some(origin)) = (
        value_of(&env, MANAGER_JWT_ENV),
        value_of(&env, API_BASE_URL_ENV),
    ) else {
        findings.check(false, || {
            format!(
                "{label}: the Manager session's env has no {MANAGER_JWT_ENV} and \
                 {API_BASE_URL_ENV}: {:?}",
                env.iter().map(|(key, _)| key.as_str()).collect::<Vec<_>>()
            )
        });
        return;
    };
    findings.check(origin == hub.origin(), || {
        format!(
            "{label}: {API_BASE_URL_ENV} is {origin}, the hub is at {}",
            hub.origin()
        )
    });

    let claims = claims_of(token);
    findings.check(claims["ah_manager_session"] == manager.as_str(), || {
        format!(
            "{label}: the token names {} not {manager}",
            claims["ah_manager_session"]
        )
    });
    findings.check(claims["sub"] == installer, || {
        format!(
            "{label}: sub is {}, the installer is {installer}",
            claims["sub"]
        )
    });
    findings.check(claims["org_id"] == org, || {
        format!(
            "{label}: org_id is {}, the tenant is {org}",
            claims["org_id"]
        )
    });
    let harness = hub.harness.as_ref().expect("an in-process hub");
    let ttl = harness.sdk_tokens.session_capability_ttl().as_secs() as i64;
    let lives = claims["exp"].as_i64().unwrap_or_default() - chrono::Utc::now().timestamp();
    findings.check((ttl - 30..=ttl + 30).contains(&lives), || {
        format!("{label}: the token lives {lives}s, a session's lifetime is {ttl}s")
    });

    // The ordinary CLI's request: the token as a Bearer, at the told origin.
    let (status, body) = with_token(hub, origin, token, "/sessions").await;
    findings.check(status == 200, || {
        format!("{label}: GET /sessions answers {status}: {body}")
    });
    let (status, body) = with_token(hub, origin, token, &format!("/sessions/{manager}/logs")).await;
    findings.check(
        status == 403 && body.contains(MANAGER_TOKEN_REFUSAL),
        || {
            format!(
                "{label}: a deny-listed route answers {status}, not the Manager refusal: {body}"
            )
        },
    );
}

/// FM23 step 2, B38: the Manager session's env carries `AH_JWT` and
/// `AH_API_BASE_URL`, the credential the ordinary CLI accepts, on a
/// single-user hub and on a multi-tenant one.
///
/// Falsifying mutation: mint without the claim and the deny-listed route no
/// longer answers with the Manager refusal and the claim check fails.
#[test]
fn the_manager_session_env_carries_credentials_the_ordinary_cli_accepts() {
    run_large("manager-session-env", || async {
        let mut findings = Findings::default();

        let single = Hub::start(HubSpec {
            single_user_jwt: true,
            ..HubSpec::new(Shape::SingleUser)
        })
        .await;
        check_manager_env(&single, default_org(), "owner", &mut findings).await;

        let multi = Hub::start(HubSpec::new(Shape::MultiTenant)).await;
        check_manager_env(&multi, ORG_A, &owner_of(ORG_A), &mut findings).await;
        findings.finish();
    });
}

/// The negative control: an ordinary session's launch environment has neither
/// the credential nor the claim, though the same executor builds it.
///
/// Falsifying mutation: mint for every session and this goes red.
#[test]
fn an_ordinary_session_gets_no_jwt() {
    run_large("manager-session-env-ordinary", || async {
        let mut findings = Findings::default();
        let hub = Hub::start(HubSpec::new(Shape::MultiTenant)).await;
        // The Manager is installed (its tenant has an installer), so a mint
        // for the worker would succeed: only the role keeps it from one.
        manager_session_of(&hub, ORG_A).await;
        let worker = worker_session(&hub, ORG_A).await;
        let env = executor_of(&hub)
            .manager_credential_env_for_test(ORG_A, &worker)
            .await
            .expect("read the worker's environment");
        findings.check(env.is_empty(), || {
            format!(
                "an ordinary session's env holds {:?}",
                env.iter().map(|(key, _)| key.as_str()).collect::<Vec<_>>()
            )
        });
        findings.finish();
    });
}

/// Every table of the hub's SQLite database as one text, to look for a string.
async fn database_text(hub: &Hub) -> String {
    use sqlx::Row;
    let pool = hub.harness.as_ref().expect("an in-process hub").db.pool().clone();
    let tables = sqlx::query("SELECT name FROM sqlite_master WHERE type = 'table'")
        .fetch_all(&pool)
        .await
        .expect("list the tables");
    let mut text = String::new();
    for table in tables {
        let table: String = table.get(0);
        let columns = sqlx::query(&format!("PRAGMA table_info(\"{table}\")"))
            .fetch_all(&pool)
            .await
            .expect("list the columns");
        if columns.is_empty() {
            continue;
        }
        let select = columns
            .iter()
            .map(|column| {
                let name: String = column.get(1);
                format!("COALESCE(CAST(\"{name}\" AS TEXT), '')")
            })
            .collect::<Vec<_>>()
            .join(" || ' ' || ");
        let rows = sqlx::query(&format!("SELECT {select} FROM \"{table}\""))
            .fetch_all(&pool)
            .await
            .unwrap_or_default();
        for row in rows {
            text.push_str(&row.try_get::<String, _>(0).unwrap_or_default());
            text.push('\n');
        }
    }
    text
}

/// The credential is neither recorded nor logged: after it is minted, no
/// stored row (the launch's task, session and contract records, events), no
/// API answer (the Manager's own view and the installer's) and no log line
/// holds its text.
///
/// Falsifying mutation: log the token and this goes red.
#[test]
fn the_token_is_not_recorded_or_logged() {
    run_large("manager-session-env-secret", || async {
        let logs = capture_logs();
        let mut findings = Findings::default();
        let hub = Hub::start(HubSpec {
            single_user_jwt: true,
            ..HubSpec::new(Shape::SingleUser)
        })
        .await;
        let org = default_org();
        let manager = manager_session_of(&hub, org).await;
        let env = executor_of(&hub)
            .manager_credential_env_for_test(org, &manager)
            .await
            .expect("read the Manager session's environment");
        let token = value_of(&env, MANAGER_JWT_ENV).expect("the Manager has a token").to_string();

        // Use it, as the session's CLI does, so its requests are logged too.
        let origin = hub.origin().to_string();
        let mut answers = Vec::new();
        for path in [
            "/sessions".to_string(),
            format!("/sessions/{manager}"),
            format!("/sessions/{manager}/logs"),
            "/tasks".to_string(),
        ] {
            answers.push((
                path.clone(),
                with_token(&hub, &origin, &token, &path).await.1,
            ));
            answers.push((
                format!("{path} (installer)"),
                hub.get(org, &path).await.1.to_string(),
            ));
        }
        for (path, body) in &answers {
            findings.check(!body.contains(&token), || {
                format!("the answer to {path} holds the token")
            });
        }
        let stored = database_text(&hub).await;
        findings.check(stored.contains(&manager), || {
            "the database scan read nothing of the Manager's session; the scan proves nothing"
                .to_string()
        });
        findings.check(!stored.contains(&token), || {
            "a stored row (launch record, contract, events, ...) holds the token".to_string()
        });
        let logged = logs.text();
        findings.check(logged.contains("Manager session credentials"), || {
            "the log capture saw no mint line; it proves nothing".to_string()
        });
        findings.check(!logged.contains(&token), || {
            "a log line holds the token".to_string()
        });
        // The token's payload is as secret as the token.
        let payload = token.split('.').nth(1).unwrap_or_default();
        findings.check(
            !logged.contains(payload) && !stored.contains(payload),
            || "the token's payload is recorded or logged".to_string(),
        );
        findings.finish();
    });
}

/// The credential is refreshed where the session's capability token is: it
/// lives as long as that token, and every launch of the session, a relaunch
/// included, mints a fresh one (the running process's environment cannot
/// change, so a session that outlives the lifetime is relaunched with a new
/// credential; the session token has the same lifetime and the same renewal).
///
/// Falsifying mutation: cache the first token (re-mint nothing) and the second
/// expiry is not later.
#[test]
fn a_relaunch_mints_a_fresh_token_of_the_session_tokens_lifetime() {
    run_large("manager-session-env-refresh", || async {
        let mut findings = Findings::default();
        let hub = Hub::start(HubSpec::new(Shape::MultiTenant)).await;
        let manager = manager_session_of(&hub, ORG_A).await;
        let executor = executor_of(&hub);
        let first = executor.manager_credential_env_for_test(ORG_A, &manager).await.unwrap();
        tokio::time::sleep(Duration::from_millis(1200)).await;
        let second = executor.manager_credential_env_for_test(ORG_A, &manager).await.unwrap();
        let (a, b) = (
            claims_of(value_of(&first, MANAGER_JWT_ENV).expect("a first token")),
            claims_of(value_of(&second, MANAGER_JWT_ENV).expect("a second token")),
        );
        let (exp_a, exp_b) = (a["exp"].as_i64().unwrap(), b["exp"].as_i64().unwrap());
        findings.check(exp_b > exp_a, || {
            format!("the relaunch's token expires at {exp_b}, not after the first's {exp_a}")
        });
        findings.check(a["ah_manager_session"] == b["ah_manager_session"], || {
            "the relaunch's token names another session".to_string()
        });
        // Both are good at the hub: a refresh does not revoke the running
        // session's token, which stays valid until its own expiry.
        let origin = hub.origin().to_string();
        for env in [&first, &second] {
            let (status, body) = with_token(
                &hub,
                &origin,
                value_of(env, MANAGER_JWT_ENV).unwrap(),
                "/sessions",
            )
            .await;
            findings.check(status == 200, || {
                format!("a token answers {status}: {body}")
            });
        }
        // The lifetime is the session token's, however long that is.
        let harness = hub.harness.as_ref().unwrap();
        let ttl = harness.sdk_tokens.session_capability_ttl().as_secs() as i64;
        let lives = exp_b - chrono::Utc::now().timestamp();
        findings.check((ttl - 30..=ttl + 30).contains(&lives), || {
            format!("the token lives {lives}s, the session token {ttl}s")
        });
        findings.finish();
    });
}

/// A credential that cannot be used is never minted: with no URL a session
/// reaches the server by, or no recorded installer on a multi-tenant hub, the
/// launch goes without `AH_JWT` (and without `AH_API_BASE_URL`).
#[test]
fn no_credential_is_minted_when_it_could_not_be_used() {
    run_large("manager-session-env-failclosed", || async {
        let mut findings = Findings::default();
        let hub = Hub::start(HubSpec::new(Shape::MultiTenant)).await;
        let manager = manager_session_of(&hub, ORG_A).await;
        let harness = hub.harness.as_ref().unwrap();
        let config = hub.server_config.as_ref().unwrap();

        // The hub is bound to an ephemeral port and names none to its sessions.
        let no_url = TaskExecutor::new(
            Arc::clone(&harness.db),
            Arc::clone(&harness.session_store),
            None,
        )
        .with_session_capabilities(
            SessionCapabilities::new(Arc::clone(&harness.sdk_tokens), None)
                .with_manager_credentials(ManagerCredentials::for_session_tokens(
                    config,
                    &harness.sdk_tokens,
                )),
        );
        let env = no_url.manager_credential_env_for_test(ORG_A, &manager).await.unwrap();
        findings.check(env.is_empty(), || {
            format!("a launch with no reachable URL still got {:?}", env.len())
        });

        // A multi-tenant tenant nobody has talked to as a user: no installer.
        let other = ServerConfig {
            jwt_secret: Some(JWT_SECRET.to_string()),
            deployment_mode: ah_rest_server::DeploymentMode::MultiTenant,
            ..ServerConfig::default()
        };
        let no_installer = TaskExecutor::new(
            Arc::clone(&harness.db),
            Arc::clone(&harness.session_store),
            None,
        )
        .with_session_capabilities(
            SessionCapabilities::new(Arc::clone(&harness.sdk_tokens), None)
                .with_manager_credentials(
                    ManagerCredentials::for_session_tokens(&other, &harness.sdk_tokens)
                        .with_api_base_url(hub.origin()),
                ),
        );
        let env = no_installer.manager_credential_env_for_test(ORG_A, &manager).await.unwrap();
        findings.check(env.is_empty(), || {
            format!(
                "a launch with no recorded installer still got {:?}",
                env.len()
            )
        });
        // The same executor and the recorded installer: it is the installer
        // that was missing.
        let env = executor_of(&hub)
            .manager_credential_env_for_test(ORG_A, &manager)
            .await
            .unwrap();
        findings.check(value_of(&env, MANAGER_JWT_ENV).is_some(), || {
            "the control launch has no credential".to_string()
        });
        findings.finish();
    });
}

/// The real-hosted platform router (`cell.router`, merged outside the tenant
/// middleware) refuses a token that carries the Manager claim, explicitly,
/// with `403` naming the Manager refusal; the tenant's own bearer is not
/// refused for that reason.
///
/// Falsifying mutation: drop the refusal and the Manager token fails on the
/// platform router by accident (`401`), not as the explicit `403`.
#[test]
fn the_hosted_platform_router_refuses_a_manager_token() {
    run_large("manager-session-env-hosted", || async {
        let mut findings = Findings::default();
        let (hub, tenants) = hosted_pg_hub::start(1, true).await;
        let tenant = &tenants[0];
        let config = ServerConfig {
            jwt_secret: Some(hosted_pg_hub::JWT_SECRET.to_string()),
            // The hosted server's own issuer and audience, as the server mints.
            jwt_issuers: Some(vec!["https://platform.agentharbor.test".to_string()]),
            jwt_audiences: Some(vec!["agent-harbor-rest".to_string()]),
            ..ServerConfig::default()
        };
        let token = mint_manager_jwt_with(
            &config,
            "a-member",
            &TenantContext::new(TenantId::new(&tenant.org_id).unwrap()),
            "ses_a_manager_session",
            Duration::from_secs(600),
        )
        .expect("mint the Manager's credential");
        for path in ["/user/me", "/catalog/extras"] {
            let response = hub
                .client
                .get(hub.url(path))
                .bearer_auth(&token)
                .header("X-AH-Tenant", &tenant.org_id)
                .header("X-AH-Team", &tenant.team_id)
                .header("host", "agent-harbor.com")
                .send()
                .await
                .expect("the platform route answers");
            let status = response.status().as_u16();
            let body = response.text().await.unwrap_or_default();
            findings.check(status == 403 && body.contains("Manager"), || {
                format!("GET {path} with a Manager token answers {status}: {body}")
            });
        }
        // The control: the tenant's own bearer is not refused as a Manager's.
        let own = hub
            .as_tenant(hub.client.get(hub.url("/user/me")), &tenant.org_id)
            .send()
            .await
            .expect("the platform route answers");
        let (status, body) = (own.status().as_u16(), own.text().await.unwrap_or_default());
        findings.check(!body.contains("Manager token"), || {
            format!("the tenant's own bearer is refused as a Manager's: {status} {body}")
        });
        findings.finish();
    });
}

/// SECURITY: the credential is minted with the owner role, so the installer
/// must be an owner of the tenant. A member (operator, plain user) who talks
/// to the Manager first does not become its installer and gets no credential
/// for it: the tenant's Manager has none until an owner talks to it; and a
/// member who talks after an owner does not displace the owner.
///
/// Falsifying mutation: record the installer whatever the caller's role and
/// the member's sub appears in the token (or the first check is red).
#[test]
fn a_member_who_talks_to_the_manager_does_not_become_its_installer() {
    run_large("manager-session-env-installer-role", || async {
        let mut findings = Findings::default();
        let hub = Hub::start(HubSpec::new(Shape::MultiTenant)).await;
        for (sub, role) in [("a-member", "operator"), ("another-member", "user")] {
            talk_as(&hub, &bearer_as(ORG_A, sub, role)).await;
        }
        let manager = hub
            .manager_sessions_within(ORG_A, 1, DUE)
            .await
            .first()
            .expect("the members' turn launched a Manager session")["id"]
            .as_str()
            .unwrap()
            .to_string();
        let executor = executor_of(&hub);
        let env = executor.manager_credential_env_for_test(ORG_A, &manager).await.unwrap();
        findings.check(env.is_empty(), || {
            format!(
                "members only talked to the Manager, yet its env holds {:?}",
                env.iter().map(|(key, _)| key.as_str()).collect::<Vec<_>>()
            )
        });
        // An owner talks; a member afterwards does not displace it.
        talk_as(&hub, &bearer_as(ORG_A, "the-owner", "owner")).await;
        talk_as(&hub, &bearer_as(ORG_A, "a-late-member", "operator")).await;
        let env = executor.manager_credential_env_for_test(ORG_A, &manager).await.unwrap();
        match value_of(&env, MANAGER_JWT_ENV) {
            Some(token) => findings.check(claims_of(token)["sub"] == "the-owner", || {
                format!(
                    "the installer is {}, not the owner",
                    claims_of(token)["sub"]
                )
            }),
            None => findings.check(false, || "the owner's turn gave no credential".to_string()),
        }
        findings.finish();
    });
}

// ---------------------------------------------------------------------------
// FM23 step 4b: a Manager session placed on a REMOTE executor (operator
// decision "approved 2026-11-28 by operator (relayed by fm-mgr)": the hub
// mints the Manager's credential and sends it with the placement dispatch).
//
// The hub is the production hosted server on the real ephemeral PostgreSQL
// (`common/hosted_pg_hub.rs`), where every session is placed on one of its
// organization's executors. The executor is played by the test at the seam a
// real one uses: its gateway login claims the durable command the hub
// enqueued for it and redeems the command's single-use credential reference
// (`ExecutorCredentialGrantStore::redeem`, what
// `ah_cli::agent::access_point::redeem_executor_credentials` runs for a
// connected executor). What it redeems is the `credential_env` the executor's
// `ExecuteAgent` handler gives the agent process. No agent process runs: the
// executor's own handling of `credential_env` is not exercised here.
// ---------------------------------------------------------------------------

/// The credentials delivered to `tenant`'s executor for each session, as the
/// executor redeems them: every agent launch it is sent within `within`,
/// until `sessions` of them have come, by session id, with its command id.
async fn delivered_by_session(
    control: &hosted_pg_hub::HostedControl,
    tenant: &hosted_pg_hub::HostedTenant,
    sessions: usize,
    within: Duration,
) -> std::collections::HashMap<String, (String, Vec<(String, String)>)> {
    use ah_executor_control_proto::PullRpcRequest;
    let mut delivered = std::collections::HashMap::new();
    let until = tokio::time::Instant::now() + within;
    while delivered.len() < sessions {
        let left = until.saturating_duration_since(tokio::time::Instant::now());
        let Some((command, request)) = control.claim(tenant, left).await else {
            break;
        };
        let PullRpcRequest::ExecuteAgent { session_id, .. } = &request else {
            continue;
        };
        let session = session_id.clone().unwrap_or_default();
        let env = control
            .redeem(tenant, &command.command_id, &request)
            .await
            .into_iter()
            .map(|entry| (entry.name, entry.value))
            .collect();
        delivered.insert(session, (command.command_id.clone(), env));
    }
    delivered
}

/// The claims of a token the hosted hub minted, verified against its signing
/// secret, issuer and audience.
fn hosted_claims_of(token: &str) -> Value {
    let mut validation = Validation::new(Algorithm::HS256);
    validation.required_spec_claims = ["exp".to_string()].into();
    validation.set_issuer(&["https://platform.agentharbor.test"]);
    validation.set_audience(&["agent-harbor-rest"]);
    decode::<Value>(
        token,
        &DecodingKey::from_secret(hosted_pg_hub::JWT_SECRET.as_bytes()),
        &validation,
    )
    .unwrap_or_else(|error| panic!("the token does not verify against the hub's secret: {error}"))
    .claims
}

/// The origin a hosted deployment's executors reach it by (the canonical
/// front door; the test hub configures none, so the default), as a Manager
/// session's CLI is told it: without `/api/v1`.
fn executor_facing_origin() -> String {
    ah_platform_api::front_door::DEFAULT_CANONICAL_ORIGIN
        .trim_end_matches('/')
        .to_string()
}

/// How long a Manager credential lives: a session capability token's
/// lifetime, which the hosted hub's issuer (the deployment key's) mints with.
fn session_token_ttl_secs() -> i64 {
    let key = ah_rest_server::sdk_auth::SdkTokenKey::from_bytes(&hosted_pg_hub::SDK_TOKEN_KEY)
        .expect("the test's SDK token key");
    ah_rest_server::sdk_auth::SdkTokenIssuer::from_key(&key)
        .session_capability_ttl()
        .as_secs() as i64
}

/// The tenant's Manager session after its owner's conversation turn (the
/// owner becomes the Manager's installer).
async fn remote_manager_session(hub: &Hub, tenant: &hosted_pg_hub::HostedTenant) -> String {
    hub.start_conversation(&tenant.org_id, "a question for the Manager").await;
    hub.manager_sessions_within(&tenant.org_id, 1, DUE)
        .await
        .first()
        .unwrap_or_else(|| {
            panic!(
                "{} has no Manager session after its owner's conversation turn",
                tenant.org_id
            )
        })["id"]
        .as_str()
        .expect("a session id")
        .to_string()
}

/// What a remotely placed Manager session's delivered credentials must be:
/// `AH_JWT` verifying against the hub's key, naming the session in its
/// Manager claim, of the session's tenant and installer, living as long as a
/// session token from about `minted_after`, and `AH_API_BASE_URL` the origin
/// the executor reaches the hub by. The token, when there is one.
fn check_remote_manager_env(
    label: &str,
    env: &[(String, String)],
    manager: &str,
    tenant: &hosted_pg_hub::HostedTenant,
    minted_after: i64,
    findings: &mut Findings,
) -> Option<String> {
    let (Some(token), Some(origin)) = (
        value_of(env, MANAGER_JWT_ENV),
        value_of(env, API_BASE_URL_ENV),
    ) else {
        findings.check(false, || {
            format!(
                "{label}: the remotely placed Manager session was delivered no {MANAGER_JWT_ENV} \
                 and {API_BASE_URL_ENV}: {:?}",
                env.iter().map(|(key, _)| key.as_str()).collect::<Vec<_>>()
            )
        });
        return None;
    };
    findings.check(origin == executor_facing_origin(), || {
        format!(
            "{label}: {API_BASE_URL_ENV} is {origin}, the executor reaches the hub at {}",
            executor_facing_origin()
        )
    });
    findings.check(!origin.contains("127.0.0.1"), || {
        format!("{label}: {API_BASE_URL_ENV} {origin} is the hub host's loopback")
    });
    let claims = hosted_claims_of(token);
    findings.check(claims["ah_manager_session"] == manager, || {
        format!(
            "{label}: the token names {} not {manager}",
            claims["ah_manager_session"]
        )
    });
    findings.check(claims["org_id"] == tenant.org_id.as_str(), || {
        format!(
            "{label}: org_id is {}, the tenant is {}",
            claims["org_id"], tenant.org_id
        )
    });
    findings.check(claims["sub"] == tenant.user_id.as_str(), || {
        format!(
            "{label}: sub is {}, the installer is {}",
            claims["sub"], tenant.user_id
        )
    });
    let ttl = session_token_ttl_secs();
    let exp = claims["exp"].as_i64().unwrap_or_default();
    let now = chrono::Utc::now().timestamp();
    findings.check(exp >= minted_after + ttl && exp <= now + ttl + 1, || {
        format!(
            "{label}: the token expires at {exp}; minted after {minted_after} with a session \
             token's lifetime ({ttl}s) it expires in [{}, {}]",
            minted_after + ttl,
            now + ttl + 1
        )
    });
    Some(token.to_string())
}

/// FM23 step 4b: a Manager session the hosted hub places on its tenant's
/// executor is delivered `AH_JWT` (a credential the hub minted for that
/// session: it verifies, its Manager claim names the session, its tenant and
/// installer are the session's) and `AH_API_BASE_URL` (the origin the
/// executor reaches the hub by), exactly as a local launch gets them; the
/// token works as a Bearer on the hub.
///
/// Falsifying mutation: dispatch without the Manager credential and the
/// delivered env has neither variable.
#[test]
fn a_manager_session_placed_on_a_remote_executor_gets_its_credential() {
    run_large("manager-remote-credential", || async {
        let mut findings = Findings::default();
        let (hub, tenants, control) = hosted_pg_hub::start_with_control(1, true).await;
        let tenant = &tenants[0];
        let minted_after = chrono::Utc::now().timestamp();
        let manager = remote_manager_session(&hub, tenant).await;
        let mut delivered = delivered_by_session(&control, tenant, 1, DUE).await;
        let Some((_, env)) = delivered.remove(&manager) else {
            panic!(
                "the Manager session {manager} was never dispatched to the tenant's executor \
                 (dispatched: {:?})",
                delivered.keys().collect::<Vec<_>>()
            );
        };
        if let Some(token) = check_remote_manager_env(
            "remote",
            &env,
            &manager,
            tenant,
            minted_after,
            &mut findings,
        ) {
            // The ordinary CLI's request, at the hub (the test cannot reach
            // the front door, so the hub's own address), as the tenant.
            let response = hub
                .client
                .get(hub.url("/sessions"))
                .bearer_auth(&token)
                .header("X-AH-Tenant", &tenant.org_id)
                .header("X-AH-Team", &tenant.team_id)
                .header("host", "agent-harbor.com")
                .send()
                .await
                .expect("GET /sessions");
            let status = response.status().as_u16();
            let body = response.text().await.unwrap_or_default();
            findings.check(status == 200, || {
                format!("the delivered token is refused on GET /sessions: {status} {body}")
            });
        }
        drop(control);
        findings.finish();
    });
}

/// The negative control: an ordinary session the same hub places on the same
/// executor, after the tenant's Manager is installed (so a mint for it would
/// succeed), is delivered neither variable; the Manager session dispatched
/// beside it is (so the absence is the role's, not a failed mint).
///
/// Falsifying mutation: mint for every placed session and this goes red.
#[test]
fn an_ordinary_session_placed_on_a_remote_executor_gets_no_manager_credential() {
    run_large("manager-remote-credential-ordinary", || async {
        let mut findings = Findings::default();
        let (hub, tenants, control) = hosted_pg_hub::start_with_control(1, true).await;
        let tenant = &tenants[0];
        let manager = remote_manager_session(&hub, tenant).await;
        let worker = worker_session(&hub, &tenant.org_id).await;
        let delivered = delivered_by_session(&control, tenant, 2, DUE).await;
        match delivered.get(&worker) {
            Some((_, env)) => findings.check(
                value_of(env, MANAGER_JWT_ENV).is_none()
                    && value_of(env, API_BASE_URL_ENV).is_none(),
                || {
                    format!(
                        "an ordinary remote session was delivered {:?}",
                        env.iter().map(|(key, _)| key.as_str()).collect::<Vec<_>>()
                    )
                },
            ),
            None => findings.check(false, || {
                format!("the ordinary session {worker} was never dispatched")
            }),
        }
        findings.check(
            delivered
                .get(&manager)
                .is_some_and(|(_, env)| value_of(env, MANAGER_JWT_ENV).is_some()),
            || "the Manager session beside it was delivered no credential".to_string(),
        );
        drop(control);
        findings.finish();
    });
}

/// Every row of every table of the hosted hub's database as one text, read as
/// the database's owner (row security does not hide a row from it).
async fn hosted_database_text(admin: &sqlx::AnyPool) -> String {
    let tables: Vec<(String, String)> = sqlx::query_as(
        "SELECT CAST(table_schema AS TEXT), CAST(table_name AS TEXT) FROM information_schema.tables \
         WHERE table_type = 'BASE TABLE' \
           AND table_schema NOT IN ('pg_catalog', 'information_schema')",
    )
    .fetch_all(admin)
    .await
    .expect("list the tables");
    let mut text = String::new();
    for (schema, table) in tables {
        let rows: Vec<(String,)> = sqlx::query_as(&format!(
            "SELECT CAST(t AS TEXT) FROM \"{schema}\".\"{table}\" t"
        ))
        .fetch_all(admin)
        .await
        .unwrap_or_else(|error| panic!("read {schema}.{table}: {error}"));
        for (row,) in rows {
            text.push_str(&row);
            text.push('\n');
        }
    }
    text
}

/// The remotely delivered credential travels only in the dispatch: neither
/// the placement's stored request (`hosted_executor_assignments`), nor the
/// durable command, nor its credential grant (sealed), nor any other row of
/// the hub's database, nor any log line of the hub holds the token or its
/// payload, before or after the executor redeemed it.
///
/// Falsifying mutation: persist the dispatched request in the placement row
/// and this goes red.
#[test]
fn the_remote_manager_credential_is_not_stored_or_logged() {
    run_large("manager-remote-credential-secret", || async {
        let logs = capture_logs();
        let mut findings = Findings::default();
        let (hub, tenants, control) = hosted_pg_hub::start_with_control(1, true).await;
        let tenant = &tenants[0];
        let manager = remote_manager_session(&hub, tenant).await;
        let delivered = delivered_by_session(&control, tenant, 1, DUE).await;
        let (command_id, env) = delivered
            .get(&manager)
            .unwrap_or_else(|| panic!("the Manager session {manager} was never dispatched"));
        let token = value_of(env, MANAGER_JWT_ENV)
            .unwrap_or_else(|| panic!("the remote Manager session was delivered no token"))
            .to_string();
        let payload = token.split('.').nth(1).unwrap_or_default().to_string();

        let stored_request: String = sqlx::query_scalar(
            "SELECT request_payload FROM public.hosted_executor_assignments WHERE session_id = $1",
        )
        .bind(&manager)
        .fetch_one(&control.admin)
        .await
        .expect("the Manager session's placement row");
        // The prompt itself names the variables, so the requests are read
        // as requests: no credential entry by either name, and no token text.
        let credential_names = |request: &ah_executor_control_proto::PullRpcRequest| match request {
            ah_executor_control_proto::PullRpcRequest::ExecuteAgent { credential_env, .. } => {
                credential_env.iter().map(|entry| entry.name.clone()).collect()
            }
            _ => Vec::new(),
        };
        let stored_names: Vec<String> = credential_names(
            &serde_json::from_str(&stored_request).expect("the stored request decodes"),
        );
        findings.check(
            !stored_request.contains(&token)
                && !stored_names
                    .iter()
                    .any(|name| name == MANAGER_JWT_ENV || name == API_BASE_URL_ENV),
            || {
                format!(
                    "the placement's stored request holds the Manager credential: {stored_names:?}"
                )
            },
        );
        let command: Option<String> =
            sqlx::query_scalar("SELECT payload FROM public.commands WHERE command_id = $1")
                .bind(command_id)
                .fetch_one(&control.admin)
                .await
                .expect("the dispatched command");
        let command = command.unwrap_or_default();
        let envelope: Value = serde_json::from_str(&command).expect("the command decodes");
        let command_names: Vec<String> = credential_names(
            &serde_json::from_value(envelope["request"].clone())
                .expect("the command's request decodes"),
        );
        findings.check(
            !command.contains(&token) && command_names.is_empty(),
            || format!("the durable command holds a credential value: {command_names:?}"),
        );

        let stored = hosted_database_text(&control.admin).await;
        findings.check(stored.contains(&manager), || {
            "the database scan read nothing of the Manager's session; it proves nothing".to_string()
        });
        findings.check(
            !stored.contains(&token) && !stored.contains(&payload),
            || "a stored row holds the remote Manager token or its payload".to_string(),
        );
        let logged = logs.text();
        findings.check(logged.contains(&manager), || {
            "the log capture saw nothing of the Manager's session; it proves nothing".to_string()
        });
        findings.check(
            !logged.contains(&token) && !logged.contains(&payload),
            || "a log line holds the remote Manager token or its payload".to_string(),
        );
        drop(control);
        findings.finish();
    });
}

/// A re-dispatch mints a fresh credential: a hub restarted while the Manager
/// session's command still waits for its executor recovers the placement and
/// dispatches it again, and what the executor then redeems is a token minted
/// by that dispatch (it expires a session token's lifetime after the
/// restart, later than one minted at the first dispatch could), valid for the
/// same session.
///
/// The restarted server is booted with a clone of the first boot's
/// configuration, whose in-memory Manager installers are shared handles, so
/// the installer the first boot recorded is known to it; a real restart has
/// none until an owner talks to the Manager again (the recovered dispatch
/// then carries no credential and logs why).
///
/// Falsifying mutation: dispatch without the Manager credential and the
/// recovered dispatch delivers none.
#[test]
fn a_re_dispatch_mints_a_fresh_remote_manager_credential() {
    run_large("manager-remote-credential-redispatch", || async {
        let mut findings = Findings::default();
        let (hub, tenants, mut control) = hosted_pg_hub::start_with_control(1, true).await;
        let tenant = &tenants[0];
        let manager = remote_manager_session(&hub, tenant).await;
        // The first dispatch has enqueued the command (unclaimed).
        let until = tokio::time::Instant::now() + DUE;
        let first_payload = loop {
            let payload: Option<String> = sqlx::query_scalar(
                "SELECT c.payload FROM public.commands c \
                 JOIN public.hosted_executor_assignments a ON a.command_id = c.command_id \
                 WHERE a.session_id = $1",
            )
            .bind(&manager)
            .fetch_optional(&control.admin)
            .await
            .expect("read the Manager session's command")
            .flatten();
            if let Some(payload) = payload {
                break payload;
            }
            assert!(
                tokio::time::Instant::now() < until,
                "the Manager session's command was never enqueued"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        // Long enough that a token minted at the first dispatch expires
        // measurably earlier than one minted after the restart.
        tokio::time::sleep(Duration::from_millis(2_500)).await;
        let restarted_at = chrono::Utc::now().timestamp();
        control.restart().await;
        // The recovered dispatch replaces the queued command's payload when
        // it carries credentials (a fresh reference); one that carries none
        // leaves it as it was, so the wait is bounded and the claim below
        // reads whatever the executor would then be sent.
        let until = tokio::time::Instant::now() + Duration::from_secs(15);
        loop {
            let payload: Option<String> = sqlx::query_scalar(
                "SELECT c.payload FROM public.commands c \
                 JOIN public.hosted_executor_assignments a ON a.command_id = c.command_id \
                 WHERE a.session_id = $1",
            )
            .bind(&manager)
            .fetch_one(&control.admin)
            .await
            .expect("the command survives the restart");
            if payload.as_deref() != Some(first_payload.as_str())
                || tokio::time::Instant::now() >= until
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let mut delivered = delivered_by_session(&control, tenant, 1, DUE).await;
        let Some((_, env)) = delivered.remove(&manager) else {
            panic!("the re-dispatched Manager session {manager} never reached its executor");
        };
        check_remote_manager_env(
            "re-dispatched",
            &env,
            &manager,
            tenant,
            restarted_at,
            &mut findings,
        );
        drop(hub);
        drop(control);
        findings.finish();
    });
}
