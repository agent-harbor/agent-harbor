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

/// How long the Manager credential of a session the hub launches on its own
/// executor lives, in seconds (FM23 step 5, Q4, approved 2026-11-29 by
/// operator, relayed by fm-mgr): the session capability token's lifetime (30
/// days by default), counted from the launch. Nothing ends a local session at
/// the maximum session lifetime, so its credential does not expire there;
/// only a placed session's credential expires at its placement deadline.
fn local_session_lifetime_secs(hub: &Hub) -> i64 {
    let config = hub.server_config.as_ref().expect("the hub's configuration");
    let harness = hub.harness.as_ref().expect("an in-process hub");
    let lifetime = harness.sdk_tokens.session_capability_ttl().as_secs() as i64;
    // A test of the lifetime proves nothing when the two coincide.
    assert_ne!(
        lifetime,
        config.platform.max_session_lifetime_secs() as i64,
        "the session token's lifetime and the maximum session lifetime are equal on this hub"
    );
    lifetime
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
    let lifetime = local_session_lifetime_secs(hub);
    let lives = claims["exp"].as_i64().unwrap_or_default() - chrono::Utc::now().timestamp();
    findings.check((lifetime - 30..=lifetime).contains(&lives), || {
        format!("{label}: the token lives {lives}s, a session token lives {lifetime}s")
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

/// The credential is refreshed at the session's renewal points (FM23 step 5,
/// Q4, approved 2026-11-29 by operator, relayed by fm-mgr): a local launch's
/// token lives as long as the session's capability token (30 days by
/// default), and every launch of the session, a relaunch included, mints a
/// fresh one whose lifetime runs from that launch (the running process's
/// environment cannot change, so the relaunch is the renewal, as it is for the
/// session's capability token).
///
/// Falsifying mutations: cache the first token (re-mint nothing) and the
/// second expiry is not later; mint a local token for the maximum session
/// lifetime (a placed session's) and the lifetime check goes red.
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
        // The session token's lifetime, counted from the relaunch.
        let lifetime = local_session_lifetime_secs(&hub);
        let lives = exp_b - chrono::Utc::now().timestamp();
        findings.check((lifetime - 30..=lifetime).contains(&lives), || {
            format!("the token lives {lives}s, a session token {lifetime}s")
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

        // A multi-tenant tenant nobody has talked to as a user: no installer,
        // neither in memory (`other` has none) nor stored with the session
        // (FM23 step 5 stores the one the owner's turn recorded; it is
        // removed here, as a session launched before any owner talked has
        // none).
        sqlx::query("DELETE FROM manager_session_installers WHERE session_id = ?")
            .bind(&manager)
            .execute(harness.db.pool())
            .await
            .expect("remove the stored installer");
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

/// How long a session capability token minted by the hosted hub's issuer (the
/// deployment key's) lives: what the Manager's credential lived before FM23
/// step 5, and what it must not live now.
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
/// Manager claim, of the session's tenant and installer, expiring exactly at
/// `deadline` (the session's lifetime: its placement's hard deadline, FM23
/// step 5, Q4), and `AH_API_BASE_URL` the origin the executor reaches the hub
/// by. The token, when there is one.
fn check_remote_manager_env(
    label: &str,
    env: &[(String, String)],
    manager: &str,
    tenant: &hosted_pg_hub::HostedTenant,
    deadline: i64,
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
    let exp = claims["exp"].as_i64().unwrap_or_default();
    findings.check(exp == deadline, || {
        format!(
            "{label}: the token expires at {exp}, the session's lifetime ends at {deadline} \
             (its placement's deadline; a session token's lifetime is {}s)",
            session_token_ttl_secs()
        )
    });
    findings.check(exp > chrono::Utc::now().timestamp(), || {
        format!("{label}: the delivered token expired at {exp}")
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
        let manager = remote_manager_session(&hub, tenant).await;
        let mut delivered = delivered_by_session(&control, tenant, 1, DUE).await;
        let Some((_, env)) = delivered.remove(&manager) else {
            panic!(
                "the Manager session {manager} was never dispatched to the tenant's executor \
                 (dispatched: {:?})",
                delivered.keys().collect::<Vec<_>>()
            );
        };
        let deadline = control.session_deadline_unix(&manager).await;
        if let Some(token) =
            check_remote_manager_env("remote", &env, &manager, tenant, deadline, &mut findings)
        {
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

/// The durable command `session_id`'s placement enqueued, once there is one:
/// its payload.
async fn queued_payload(control: &hosted_pg_hub::HostedControl, session_id: &str) -> String {
    let until = tokio::time::Instant::now() + DUE;
    loop {
        let payload: Option<String> = sqlx::query_scalar(
            "SELECT c.payload FROM public.commands c \
             JOIN public.hosted_executor_assignments a ON a.command_id = c.command_id \
             WHERE a.session_id = $1",
        )
        .bind(session_id)
        .fetch_optional(&control.admin)
        .await
        .expect("read the session's command")
        .flatten();
        if let Some(payload) = payload {
            return payload;
        }
        assert!(
            tokio::time::Instant::now() < until,
            "the command of {session_id} was never enqueued"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Wait, after a restart, until the recovered dispatch of `session_id` has
/// replaced its queued command's payload `first` (a dispatch that carries
/// credentials installs a fresh reference; one that carries none leaves the
/// payload's credential reference out), up to 15 s: the claim that follows
/// reads whatever the executor would then be sent.
async fn await_redispatch(control: &hosted_pg_hub::HostedControl, session_id: &str, first: &str) {
    let until = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let payload: Option<String> = sqlx::query_scalar(
            "SELECT c.payload FROM public.commands c \
             JOIN public.hosted_executor_assignments a ON a.command_id = c.command_id \
             WHERE a.session_id = $1",
        )
        .bind(session_id)
        .fetch_one(&control.admin)
        .await
        .expect("the command survives the restart");
        if payload.as_deref() != Some(first) || tokio::time::Instant::now() >= until {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// A re-dispatch mints a fresh credential: a hub restarted while the Manager
/// session's command still waits for its executor recovers the placement and
/// dispatches it again, and what the executor then redeems is a token minted
/// by that dispatch (the renewal point of a placed session; FM23 step 5, Q4),
/// valid for the same session and expiring at the session's lifetime (its
/// placement's deadline, which the restart does not move).
///
/// The restarted server is booted with a clone of the first boot's
/// configuration, whose in-memory Manager installers are shared handles;
/// [`a_manager_credential_survives_a_restart_with_fresh_state`] restarts it
/// with none.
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
        let first_payload = queued_payload(&control, &manager).await;
        control.restart().await;
        await_redispatch(&control, &manager, &first_payload).await;
        let mut delivered = delivered_by_session(&control, tenant, 1, DUE).await;
        let Some((_, env)) = delivered.remove(&manager) else {
            panic!("the re-dispatched Manager session {manager} never reached its executor");
        };
        let deadline = control.session_deadline_unix(&manager).await;
        check_remote_manager_env(
            "re-dispatched",
            &env,
            &manager,
            tenant,
            deadline,
            &mut findings,
        );
        drop(hub);
        drop(control);
        findings.finish();
    });
}

/// FM23 step 5, Q3 (approved 2026-11-29 by operator, relayed by fm-mgr): the
/// Manager's installer is stored with the Manager session's durable record, so
/// its credential survives a real hub restart. The hub is restarted as a new
/// process would be ([`hosted_pg_hub::HostedControl::restart_fresh`]: no
/// in-memory Manager state is shared with the first boot, and nobody talks to
/// the Manager again) while the Manager session's command still waits for its
/// executor; the recovered dispatch, the renewal point of a placed session,
/// delivers a freshly minted token that names the session and its installer
/// (the tenant's owner, read back from the database) and expires at the
/// session's lifetime. The secret is in no stored row and no log line, the
/// durable installer record included, before and after the restart.
///
/// Falsifying mutations: do not persist the installer, and the recovered
/// dispatch has no installer to act as (no token); skip the mint at the
/// re-dispatch, and the recovered command carries no credential reference.
#[test]
fn a_manager_credential_survives_a_restart_with_fresh_state() {
    run_large("manager-remote-credential-restart", || async {
        let logs = capture_logs();
        let mut findings = Findings::default();
        let (hub, tenants, mut control) = hosted_pg_hub::start_with_control(1, true).await;
        let tenant = &tenants[0];
        let manager = remote_manager_session(&hub, tenant).await;
        let first_payload = queued_payload(&control, &manager).await;
        findings.check(
            control.config.manager_tenants.installer_of(&tenant.org_id).as_deref()
                == Some(tenant.user_id.as_str()),
            || "the first boot did not record the owner as the Manager's installer".to_string(),
        );
        control.restart_fresh().await;
        // The restarted server is a new process's: it knows no installer.
        findings.check(
            control.config.manager_tenants.installer_of(&tenant.org_id).is_none(),
            || {
                "the restarted server shares the first boot's installers; the test is vacuous"
                    .to_string()
            },
        );
        await_redispatch(&control, &manager, &first_payload).await;
        let mut delivered = delivered_by_session(&control, tenant, 1, DUE).await;
        let Some((_, env)) = delivered.remove(&manager) else {
            panic!("the recovered Manager session {manager} never reached its executor");
        };
        let deadline = control.session_deadline_unix(&manager).await;
        let token = check_remote_manager_env(
            "recovered after a fresh restart",
            &env,
            &manager,
            tenant,
            deadline,
            &mut findings,
        );
        if let Some(token) = token {
            let payload = token.split('.').nth(1).unwrap_or_default().to_string();
            let stored = hosted_database_text(&control.admin).await;
            findings.check(
                stored.contains(&manager) && stored.contains(&tenant.user_id),
                || "the database scan read nothing of the session or its installer".to_string(),
            );
            findings.check(
                !stored.contains(&token) && !stored.contains(&payload),
                || "a stored row holds the renewed Manager token or its payload".to_string(),
            );
            let logged = logs.text();
            findings.check(logged.contains(&manager), || {
                "the log capture saw nothing of the Manager's session; it proves nothing"
                    .to_string()
            });
            findings.check(
                !logged.contains(&token) && !logged.contains(&payload),
                || "a log line holds the renewed Manager token or its payload".to_string(),
            );
        }
        drop(hub);
        drop(control);
        findings.finish();
    });
}

// ---------------------------------------------------------------------------
// FM23 step 5, Q2 (approved 2026-11-29 by operator, relayed by fm-mgr): a
// RESUMED Manager session gets a fresh credential in the `ResumeAgent` request,
// a versioned wire change: only an executor whose `sessions.resume` is version
// 1.1 or later redeems a `ResumeAgent`'s credential reference, so only such an
// executor is sent one.
//
// The continuation route places only on a single-user hub with BYO executors
// (a hosted deployment answers `503`), so the hub is a single-user server on
// SQLite with the BYO fleet enabled and an executor credential key. The
// resumed session is an imported (archived) session bound to the Manager's
// launch contract (`test_harness::record_manager_launch`, what the Manager's
// own launch writes). The executor is enrolled by writing what its `Hello`
// writes (SVID, gateway lease, features), and played at the seam a real one
// uses: the gateway claims the durable command and the executor redeems its
// single-use credential reference. No agent runs.
// ---------------------------------------------------------------------------

/// The owner API key of the resume hub.
const RESUME_OWNER_KEY: &str = "fm23-resume-owner-key";

/// The executor credential key the resume hub seals grants with.
const RESUME_CREDENTIAL_KEY: [u8; 32] = [0x7a; 32];

/// The key the resume hub's session tokens are signed with, so a test mints
/// one as a launch does.
const RESUME_SDK_TOKEN_KEY: [u8; 32] = [0x5c; 32];

/// A single-user hub with BYO executors on SQLite (`continuations/launch`
/// places only there).
struct ResumeHub {
    base: String,
    db: Arc<ah_local_db::Database>,
    config: ServerConfig,
    client: reqwest::Client,
    handle: tokio::task::JoinHandle<()>,
    _tmp: tempfile::TempDir,
}

impl Drop for ResumeHub {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl ResumeHub {
    async fn start() -> Self {
        use ah_rest_server::Server;
        use ah_rest_server::dependencies::DefaultServerDependencies;
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let recordings_dir = tmp.path().join("recordings");
        std::fs::create_dir_all(&recordings_dir).expect("recordings dir");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let mut config = ServerConfig {
            bind_addr: addr,
            recordings_dir: Some(recordings_dir),
            deployment_mode: ah_rest_server::DeploymentMode::SingleUser,
            jwt_secret: Some(JWT_SECRET.to_string()),
            api_key: Some(RESUME_OWNER_KEY.to_string()),
            api_keys: Some(std::collections::HashMap::new()),
            ..Default::default()
        };
        config.platform.byo_executor_enabled = true;
        config.platform.executor_credential_key =
            ah_local_db::ExecutorCredentialKey::from_bytes(&RESUME_CREDENTIAL_KEY);
        config.platform.sdk_token_key =
            ah_rest_server::sdk_auth::SdkTokenKey::from_bytes(&RESUME_SDK_TOKEN_KEY);
        let deps = DefaultServerDependencies::new_read_only(config.clone()).await.expect("deps");
        let (state, mut abort_handles) = deps.into_state_with_abort_handles();
        let db = state.db.clone();
        let server = Server::with_state(config.clone(), state).await.expect("server");
        let server = server.bind_with_listener(listener).await.expect("listener");
        let base = format!("http://{addr}");
        let handle = tokio::spawn(async move {
            let _ = server.serve().await;
            for abort in abort_handles.drain(..) {
                abort.abort();
            }
        });
        let client = reqwest::Client::new();
        let until = tokio::time::Instant::now() + Duration::from_secs(20);
        while client
            .get(format!("{base}/api/v1/healthz"))
            .send()
            .await
            .map(|response| !response.status().is_success())
            .unwrap_or(true)
        {
            assert!(
                tokio::time::Instant::now() < until,
                "the resume hub never became healthy"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Self {
            base,
            db,
            config,
            client,
            handle,
            _tmp: tmp,
        }
    }

    async fn post(&self, path: &str, body: &Value) -> (u16, Value) {
        let response = self
            .client
            .post(format!("{}{path}", self.base))
            .header("Authorization", format!("ApiKey {RESUME_OWNER_KEY}"))
            .json(body)
            .send()
            .await
            .unwrap_or_else(|error| panic!("POST {path}: {error}"));
        let status = response.status().as_u16();
        let text = response.text().await.unwrap_or_default();
        (
            status,
            serde_json::from_str(&text).unwrap_or(Value::String(text)),
        )
    }

    /// An archived session of the hub (imported, as an executor's archive
    /// registers one): its id.
    async fn archived_session(&self, native_id: &str) -> String {
        use sha2::Digest as _;
        let native = format!("native bytes of {native_id}\n");
        let (status, body) = self
            .post(
                "/api/v1/sessions/import",
                &json!({
                    "agent": "claude-code",
                    "native_session_id": native_id,
                    "cwd": "/home/u/project",
                    "converter_version": 1,
                    "native_len": native.len(),
                    "native_sha256": hex::encode(sha2::Sha256::digest(native.as_bytes())),
                    "device_id": ah_device_id::DeviceId::random().as_str(),
                }),
            )
            .await;
        assert_eq!(status, 200, "import the archived session: {body}");
        body["session_id"].as_str().expect("session_id").to_string()
    }

    /// Enroll `executor` as its `Hello` would, advertising `sessions.resume`
    /// at `resume_version` for archived sources; the gateway node it is
    /// connected through.
    async fn enroll_executor(&self, executor: &str, resume_version: &str) -> String {
        use ah_domain_types::executor_features::{
            FeatureDescriptor, FeatureHealth, FeatureScope, canonical,
        };
        let org = ah_local_db::DEFAULT_TENANT_ID;
        let now = chrono::Utc::now().timestamp();
        let gateway = format!("gateway-{executor}");
        let serial = format!("serial-{executor}");
        ah_local_db::ServerNodeStore::new(self.db.pool())
            .register(&gateway, "test", &format!("internal-{gateway}"))
            .await
            .expect("register the gateway node");
        ah_local_db::IssuedSvidStore::new(self.db.pool())
            .record_issued(&ah_local_db::IssuedSvidRow {
                serial_hex: serial.clone(),
                tenant: org.to_string(),
                team_id: None,
                owner_user_id: None,
                project: None,
                vm_id: executor.to_string(),
                spiffe_id: format!("spiffe://example.test/ah/executor/{executor}"),
                issued_at: now - 1,
                expires_at: now + 3_600,
                revoked_at: None,
                session: None,
                managed: None,
            })
            .await
            .expect("record the executor's SVID");
        ah_local_db::ExecutorGatewayStore::new(self.db.pool())
            .claim_authorized(
                ah_local_db::DEFAULT_CELL_ID,
                executor,
                org,
                &gateway,
                300,
                &serial,
            )
            .await
            .expect("the executor's live gateway lease");
        let mut sources = std::collections::BTreeMap::new();
        sources.insert(
            ah_executor_control_proto::SESSION_RESUME_SOURCES_ATTRIBUTE.to_string(),
            json!([ah_executor_control_proto::RESUME_SOURCE_ARCHIVED]),
        );
        ah_local_db::ExecutorFeaturesStore::new(self.db.pool())
            .replace_features_for_org(
                executor,
                org,
                &[FeatureDescriptor {
                    name: canonical::SESSIONS_RESUME.clone(),
                    version: resume_version.to_string(),
                    attributes: sources,
                    scope: FeatureScope::SystemWide,
                    health: FeatureHealth::Available,
                }],
            )
            .await
            .expect("the executor's advertised features");
        gateway
    }

    /// Launch the continuation of `source` on `executor`: its id.
    async fn resume_on(&self, source: &str, executor: &str) -> String {
        let continuation = uuid::Uuid::new_v4().to_string();
        let (status, body) = self
            .post(
                &format!("/api/v1/sessions/{source}/continuations/launch"),
                &json!({"executor": executor, "agent": "claude-code",
                        "prompt": "go on", "continuation_id": continuation}),
            )
            .await;
        assert_eq!(status, 202, "launch the continuation of {source}: {body}");
        continuation
    }

    /// The `ResumeAgent` the continuation's dispatch enqueued, claimed as the
    /// executor's gateway connection claims it: the command id and the
    /// request as JSON.
    async fn claim_resume(&self, gateway: &str, executor: &str) -> (String, Value) {
        let commands = ah_local_db::CommandStore::new(self.db.pool());
        let connection = [ah_local_db::OwnedExecutor::in_org(
            executor.to_string(),
            ah_local_db::DEFAULT_TENANT_ID.to_string(),
        )];
        let until = tokio::time::Instant::now() + DUE;
        let claimed = loop {
            if let Some(command) = commands
                .claim_next_for(gateway, &connection, 60)
                .await
                .expect("the gateway claims the executor's command")
            {
                break command;
            }
            assert!(
                tokio::time::Instant::now() < until,
                "no command reached executor {executor}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        let envelope: Value = serde_json::from_str(
            claimed.payload.as_deref().expect("the command carries its pull-RPC envelope"),
        )
        .expect("the envelope is JSON");
        assert_eq!(
            envelope["request"]["method"], "resume_agent",
            "the continuation's command is a ResumeAgent: {envelope}"
        );
        (claimed.command_id.clone(), envelope["request"].clone())
    }

    /// The credentials `request`'s reference redeems for, as `executor`
    /// redeems them; none when it carries no reference.
    async fn redeem(
        &self,
        executor: &str,
        command_id: &str,
        request: &Value,
    ) -> Vec<(String, String)> {
        let Some(reference) = request["credential_reference"].as_str() else {
            return Vec::new();
        };
        let key = ah_local_db::ExecutorCredentialKey::from_bytes(&RESUME_CREDENTIAL_KEY)
            .expect("the test's executor credential key");
        let plaintext = ah_local_db::ExecutorCredentialGrantStore::new(self.db.pool())
            .redeem(
                &key,
                &ah_local_db::GrantBinding {
                    org_id: ah_local_db::DEFAULT_TENANT_ID,
                    executor_id: executor,
                    command_id,
                },
                reference,
            )
            .await
            .expect("the command's own executor redeems its credential reference");
        serde_json::from_slice::<ah_executor_control_proto::CredentialBundle>(&plaintext)
            .expect("a redeemed bundle decodes")
            .credential_env
            .into_iter()
            .map(|entry| (entry.name, entry.value))
            .collect()
    }

    /// The hard deadline of `session_id`'s placement, in Unix seconds: the
    /// session's lifetime.
    async fn session_deadline_unix(&self, session_id: &str) -> i64 {
        let assigned_at: String = sqlx::query_scalar(
            "SELECT assigned_at FROM hosted_executor_assignments WHERE session_id = ?",
        )
        .bind(session_id)
        .fetch_one(self.db.pool())
        .await
        .unwrap_or_else(|error| panic!("the placement of {session_id}: {error}"));
        ah_local_db::hosted_session_deadline(
            &assigned_at,
            self.config.platform.max_session_lifetime_secs(),
        )
        .expect("the placement time parses")
        .timestamp()
    }

    /// Whether a credential grant is stored for `command_id`.
    async fn has_grant(&self, command_id: &str) -> bool {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM executor_credential_grants WHERE command_id = ?",
        )
        .bind(command_id)
        .fetch_one(self.db.pool())
        .await
        .expect("count the command's credential grants");
        count > 0
    }
}

/// Every row of the resume hub's SQLite database as one text.
async fn sqlite_text(db: &ah_local_db::Database) -> String {
    use sqlx::Row;
    let pool = db.pool().clone();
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
        for row in sqlx::query(&format!("SELECT {select} FROM \"{table}\""))
            .fetch_all(&pool)
            .await
            .unwrap_or_default()
        {
            text.push_str(&row.try_get::<String, _>(0).unwrap_or_default());
            text.push('\n');
        }
    }
    text
}

/// The version of `sessions.resume` an executor that redeems a `ResumeAgent`'s
/// credential reference advertises (FM23 step 5): `1.1.0`.
const RESUME_WITH_CREDENTIALS: &str = "1.1.0";

/// The version an executor built before FM23 step 5 advertises.
const RESUME_BEFORE_CREDENTIALS: &str = "1.0.0";

/// FM23 step 5, Q2: the continuation of a Manager session, resumed on an
/// executor whose `sessions.resume` takes credentials, is delivered a fresh
/// `AH_JWT` (verifying, naming the resumed Manager session, the single-user
/// owner as `sub`, expiring at the continuation's lifetime: its placement's
/// deadline) and `AH_API_BASE_URL` (the origin executors reach the hub by),
/// through the same channel as a dispatch: the durable command carries only a
/// single-use credential reference, the token sealed in its grant. Neither the
/// placement's stored request, nor any row of the database, nor any log line
/// holds the token or its payload.
///
/// Falsifying mutation: drop the resume token and the delivered environment is
/// empty.
#[test]
fn a_resumed_manager_session_gets_a_fresh_credential() {
    run_large("manager-resume-credential", || async {
        let logs = capture_logs();
        let mut findings = Findings::default();
        let hub = ResumeHub::start().await;
        let source = hub.archived_session("fm23-resume-manager").await;
        ah_rest_server::test_harness::record_manager_launch(&hub.db, &source, "evaluation")
            .await
            .expect("bind the source to the Manager's launch contract");
        let gateway = hub.enroll_executor("fm23-resume-executor", RESUME_WITH_CREDENTIALS).await;
        let continuation = hub.resume_on(&source, "fm23-resume-executor").await;
        let (command_id, request) = hub.claim_resume(&gateway, "fm23-resume-executor").await;
        findings.check(
            request
                .get("credential_env")
                .is_none_or(|env| env.as_array().is_some_and(Vec::is_empty)),
            || format!("the durable command carries credential values: {request}"),
        );
        let env = hub.redeem("fm23-resume-executor", &command_id, &request).await;
        let (Some(token), Some(origin)) = (
            value_of(&env, MANAGER_JWT_ENV),
            value_of(&env, API_BASE_URL_ENV),
        ) else {
            findings.check(false, || {
                format!(
                    "the resumed Manager session was delivered no {MANAGER_JWT_ENV} and \
                     {API_BASE_URL_ENV}: {:?} (request: {request})",
                    env.iter().map(|(key, _)| key.as_str()).collect::<Vec<_>>()
                )
            });
            findings.finish();
            return;
        };
        findings.check(origin == executor_facing_origin(), || {
            format!(
                "{API_BASE_URL_ENV} is {origin}, executors reach the hub at the canonical origin"
            )
        });
        let claims = claims_of(token);
        findings.check(claims["ah_manager_session"] == source.as_str(), || {
            format!(
                "the resumed token names {}, not the resumed Manager session {source}",
                claims["ah_manager_session"]
            )
        });
        findings.check(claims["sub"] == "owner", || {
            format!("sub is {}, the single-user owner is `owner`", claims["sub"])
        });
        findings.check(claims["org_id"] == default_org(), || {
            format!("org_id is {}", claims["org_id"])
        });
        let deadline = hub.session_deadline_unix(&continuation).await;
        findings.check(claims["exp"].as_i64() == Some(deadline), || {
            format!(
                "the resumed token expires at {}, the continuation's lifetime ends at {deadline}",
                claims["exp"]
            )
        });

        let payload = token.split('.').nth(1).unwrap_or_default().to_string();
        let stored_request: String = sqlx::query_scalar(
            "SELECT request_payload FROM hosted_executor_assignments WHERE session_id = ?",
        )
        .bind(&continuation)
        .fetch_one(hub.db.pool())
        .await
        .expect("the continuation's placement");
        findings.check(
            !stored_request.contains("credential") && !stored_request.contains(token),
            || format!("the placement's stored request holds a credential: {stored_request}"),
        );
        let stored = sqlite_text(&hub.db).await;
        findings.check(stored.contains(&continuation), || {
            "the database scan read nothing of the continuation; it proves nothing".to_string()
        });
        findings.check(
            !stored.contains(token) && !stored.contains(&payload),
            || "a stored row holds the resumed Manager token or its payload".to_string(),
        );
        let logged = logs.text();
        findings.check(logged.contains(&continuation), || {
            "the log capture saw nothing of the continuation; it proves nothing".to_string()
        });
        findings.check(
            !logged.contains(token) && !logged.contains(&payload),
            || "a log line holds the resumed Manager token or its payload".to_string(),
        );
        findings.finish();
    });
}

/// The negative control of Q2: the continuation of an ordinary session (no
/// Manager launch contract), on the same kind of executor, carries no
/// credential reference and no grant; the Manager's beside it does (so the
/// absence is the role's, not a failed mint).
///
/// Falsifying mutation: mint for every resumed session and this goes red.
#[test]
fn a_resumed_ordinary_session_gets_no_manager_credential() {
    run_large("manager-resume-credential-ordinary", || async {
        let mut findings = Findings::default();
        let hub = ResumeHub::start().await;
        let ordinary = hub.archived_session("fm23-resume-ordinary").await;
        let manager = hub.archived_session("fm23-resume-manager-control").await;
        ah_rest_server::test_harness::record_manager_launch(&hub.db, &manager, "evaluation")
            .await
            .expect("bind the control to the Manager's launch contract");
        let gateway = hub.enroll_executor("fm23-resume-executor", RESUME_WITH_CREDENTIALS).await;
        hub.resume_on(&ordinary, "fm23-resume-executor").await;
        let (command_id, request) = hub.claim_resume(&gateway, "fm23-resume-executor").await;
        findings.check(
            request.get("credential_reference").is_none() && !hub.has_grant(&command_id).await,
            || format!("an ordinary resumed session was sent a credential: {request}"),
        );
        hub.resume_on(&manager, "fm23-resume-executor").await;
        let (command_id, request) = hub.claim_resume(&gateway, "fm23-resume-executor").await;
        let env = hub.redeem("fm23-resume-executor", &command_id, &request).await;
        findings.check(value_of(&env, MANAGER_JWT_ENV).is_some(), || {
            format!("the resumed Manager session beside it got no credential: {request}")
        });
        findings.finish();
    });
}

/// Q2's compatibility with executors built before it: an executor whose
/// `sessions.resume` is 1.0.0 cannot redeem a `ResumeAgent`'s credential
/// reference (it predates the field), so the resumed Manager session placed on
/// it is still resumed (the continuation is placed and its command sent, as
/// before) but is sent no credential at all: the request has no credential
/// field, so it is exactly what such an executor decodes, and no grant is
/// sealed for a reference nobody would redeem.
///
/// Falsifying mutation: send the credential whatever the executor advertises
/// (an unversioned field) and this goes red.
#[test]
fn an_executor_before_resume_credentials_is_sent_none() {
    run_large("manager-resume-credential-old-executor", || async {
        let mut findings = Findings::default();
        let hub = ResumeHub::start().await;
        let source = hub.archived_session("fm23-resume-manager-old").await;
        ah_rest_server::test_harness::record_manager_launch(&hub.db, &source, "evaluation")
            .await
            .expect("bind the source to the Manager's launch contract");
        let gateway = hub.enroll_executor("fm23-old-executor", RESUME_BEFORE_CREDENTIALS).await;
        hub.resume_on(&source, "fm23-old-executor").await;
        let (command_id, request) = hub.claim_resume(&gateway, "fm23-old-executor").await;
        let keys: Vec<&String> =
            request.as_object().map(|o| o.keys().collect()).unwrap_or_default();
        findings.check(!keys.iter().any(|key| key.contains("credential")), || {
            format!("an executor before resume credentials was sent {keys:?}: {request}")
        });
        findings.check(!hub.has_grant(&command_id).await, || {
            "a credential grant was sealed for an executor that cannot redeem it".to_string()
        });
        findings.finish();
    });
}

// ---------------------------------------------------------------------------
// Which sessions of the Manager's task are Manager sessions
// (`ah_rest_server::admission::manager_session_contract`): the ones the
// server recorded as created by the Manager's launch, and no session that
// joined the task afterwards. The Manager is launched through the production
// path and the others are added through the public routes. A state only an
// earlier server leaves, or one no route produces, is written to the database
// directly; each such test says which.
// ---------------------------------------------------------------------------

/// Run `statement` (its `?` bound to `values`) on an in-process database.
async fn execute(db: &ah_local_db::Database, statement: &str, values: &[&str]) -> u64 {
    let mut query = sqlx::query(statement);
    for value in values {
        query = query.bind(value.to_string());
    }
    query
        .execute(db.pool())
        .await
        .unwrap_or_else(|error| panic!("{statement}: {error}"))
        .rows_affected()
}

/// The task `session` belongs to.
async fn task_of(db: &ah_local_db::Database, session: &str) -> String {
    sqlx::query_scalar("SELECT task_id FROM sessions WHERE id = ?")
        .bind(session)
        .fetch_one(db.pool())
        .await
        .unwrap_or_else(|error| panic!("the task of {session}: {error}"))
}

fn database_of(hub: &Hub) -> Arc<ah_local_db::Database> {
    Arc::clone(&hub.harness.as_ref().expect("an in-process hub").db)
}

/// `POST /sessions` into `task`, with `extra` fields: the new session's id.
async fn add_session(hub: &Hub, org: &str, task: &str, extra: Value) -> String {
    let choice = manager_choice();
    let mut request = json!({
        "prompt": "a session added to the task",
        "task_id": task,
        "agent": {
            "agent": { "software": choice.agent },
            "model": choice.model.clone().unwrap_or_default(),
        },
    });
    for (name, value) in extra.as_object().expect("an object of extra fields") {
        request[name] = value.clone();
    }
    let (status, body) = hub.post(org, "/sessions", &request).await;
    assert!(
        (200..300).contains(&status),
        "the added session was refused ({status}): {body}"
    );
    body["session_id"]
        .as_str()
        .unwrap_or_else(|| panic!("a session id: {body}"))
        .to_string()
}

/// A snapshot of `session`'s workspace: its id.
async fn snapshot_of(hub: &Hub, org: &str, session: &str) -> String {
    let (status, snapshot) = hub.post(org, "/snapshots", &json!({ "sessionId": session })).await;
    assert_eq!(status, 201, "snapshot {session}: {snapshot}");
    snapshot["id"]
        .as_str()
        .unwrap_or_else(|| panic!("a snapshot id: {snapshot}"))
        .to_string()
}

/// A person's branch of `session`, from a snapshot of its workspace: the
/// child's id.
async fn branch_of(hub: &Hub, org: &str, session: &str) -> String {
    let snapshot = snapshot_of(hub, org, session).await;
    let (status, branch) = hub
        .post(
            org,
            &format!("/sessions/{session}/branch"),
            &json!({
                "snapshotId": snapshot,
                "name": "a-persons-branch",
                "injectedMessage": "try the other approach",
            }),
        )
        .await;
    assert_eq!(status, 201, "branch {session}: {branch}");
    branch["id"]
        .as_str()
        .unwrap_or_else(|| panic!("the branch's session id: {branch}"))
        .to_string()
}

/// Every way a session joins the task of `manager` after its launch: named by
/// its task id, with the Manager as its parent too, and as a person's branch
/// of the Manager's session. Each is in the Manager's task (asserted), so only
/// the record tells it from the Manager.
async fn sessions_added_to(hub: &Hub, org: &str, manager: &str) -> Vec<(&'static str, String)> {
    let db = database_of(hub);
    let task = task_of(&db, manager).await;
    let added = vec![
        (
            "a session added by task id",
            add_session(hub, org, &task, json!({})).await,
        ),
        (
            "a session added with the Manager as its parent",
            add_session(
                hub,
                org,
                &task,
                json!({ "parentSessionId": manager, "parentSessionIds": [manager] }),
            )
            .await,
        ),
        (
            "a person's branch of the Manager's session",
            branch_of(hub, org, manager).await,
        ),
    ];
    for (what, session) in &added {
        assert_eq!(
            task_of(&db, session).await,
            task,
            "vacuity: {what} is in the Manager's task"
        );
    }
    added
}

/// The names in the environment a launch of `session` would give its agent.
async fn credential_names(hub: &Hub, org: &str, session: &str) -> Vec<String> {
    executor_of(hub)
        .manager_credential_env_for_test(org, session)
        .await
        .unwrap_or_else(|error| panic!("the environment of {session}: {error}"))
        .into_iter()
        .map(|(name, _)| name)
        .collect()
}

/// A session that joined the Manager's task after its launch is launched
/// without the Manager's credential, however it joined; the Manager's own
/// session still gets it, on every launch.
///
/// Falsifying mutation: recognize a Manager session by its task's contract and
/// the check of each added session fails.
#[test]
fn a_session_added_to_the_managers_task_gets_no_credential() {
    run_large("manager-task-added-env", || async {
        let mut findings = Findings::default();
        let hub = Hub::start(HubSpec::new(Shape::MultiTenant)).await;
        let manager = manager_session_of(&hub, ORG_A).await;
        for (what, session) in Box::pin(sessions_added_to(&hub, ORG_A, &manager)).await {
            let names = credential_names(&hub, ORG_A, &session).await;
            findings.check(names.is_empty(), || {
                format!("{what} is launched with {names:?}")
            });
        }
        // Each call reads the record anew from an executor of its own, as the
        // first launch, a relaunch and a launch after a restart do.
        for launch in ["the first launch", "a relaunch"] {
            let names = credential_names(&hub, ORG_A, &manager).await;
            findings.check(names.iter().any(|name| name == MANAGER_JWT_ENV), || {
                format!("{launch} of the Manager's own session holds {names:?}")
            });
        }
        findings.finish();
    });
}

/// `method path` with a session's own capability token: the status and body.
async fn with_session_token(
    client: &reqwest::Client,
    method: reqwest::Method,
    url: String,
    token: &str,
    body: Option<Value>,
) -> (u16, String) {
    let mut request = client
        .request(method, &url)
        .header("authorization", format!("AhSessionToken {token}"));
    if let Some(body) = body {
        request = request.json(&body);
    }
    let response = request.send().await.unwrap_or_else(|error| panic!("{url}: {error}"));
    (
        response.status().as_u16(),
        response.text().await.unwrap_or_default(),
    )
}

/// The own session token of a session that joined the Manager's task is
/// refused (`403`, as no session of the Manager) where the Manager's
/// conversations are listed, started, read and answered, and nothing is
/// added to the conversation; the Manager's own token reads it.
///
/// Falsifying mutation: recognize a Manager session by its task's contract in
/// `data_auth::manager_session` and every request is admitted.
#[test]
fn the_session_token_of_an_added_session_is_refused_on_the_managers_conversations() {
    run_large("manager-task-added-token", || async {
        let mut findings = Findings::default();
        let hub = Hub::start(HubSpec::new(Shape::MultiTenant)).await;
        let manager = manager_session_of(&hub, ORG_A).await;
        let conversation = hub.start_conversation(ORG_A, "another question").await;
        let one = format!("/manager/conversations/{conversation}");
        let turns = format!("{one}/turns");
        let issuer = Arc::clone(&hub.harness.as_ref().expect("an in-process hub").sdk_tokens);
        let (_, before) = hub.get(ORG_A, &turns).await;
        for (what, session) in Box::pin(sessions_added_to(&hub, ORG_A, &manager)).await {
            let token = issuer.mint_session_capability_token(&session, &[]).expect("mint");
            for (method, path, body) in [
                (reqwest::Method::GET, "/manager/conversations", None),
                (
                    reqwest::Method::POST,
                    "/manager/conversations",
                    Some(json!({ "message": "a conversation of an added session" })),
                ),
                (reqwest::Method::GET, one.as_str(), None),
                (reqwest::Method::GET, turns.as_str(), None),
                (
                    reqwest::Method::POST,
                    turns.as_str(),
                    Some(json!({ "text": "a turn of an added session" })),
                ),
            ] {
                let (status, answer) =
                    with_session_token(&hub.client, method.clone(), hub.url(path), &token, body)
                        .await;
                findings.check(
                    status == 403 && answer.contains("is not a session of the workspace's Manager"),
                    || format!("{what}: {method} {path} answers {status}: {answer}"),
                );
            }
        }
        let (_, after) = hub.get(ORG_A, &turns).await;
        findings.check(
            after["items"].as_array().map(Vec::len) == before["items"].as_array().map(Vec::len),
            || format!("the conversation's turns changed: {before} became {after}"),
        );
        let token = issuer.mint_session_capability_token(&manager, &[]).expect("mint");
        let (status, answer) = with_session_token(
            &hub.client,
            reqwest::Method::GET,
            hub.url(&one),
            &token,
            None,
        )
        .await;
        findings.check(status == 200, || {
            format!("the Manager's own token answers {status}: {answer}")
        });
        findings.finish();
    });
}

/// `POST path` with the SDK token of `task`: the id of the session it creates.
async fn sdk_session(hub: &Hub, org: &str, task: &str, path: &str, body: &Value) -> String {
    let token = hub
        .harness
        .as_ref()
        .expect("an in-process hub")
        .sdk_tokens
        .mint_manager_token_for_tenant(task, Some(org))
        .expect("mint the task's SDK token");
    let response = hub
        .client
        .post(hub.url(path))
        .header("authorization", format!("AhSdkToken {token}"))
        .json(body)
        .send()
        .await
        .unwrap_or_else(|error| panic!("POST {path}: {error}"));
    let status = response.status().as_u16();
    let answer: Value = response.json().await.unwrap_or(Value::Null);
    assert_eq!(status, 201, "POST {path}: {answer}");
    answer["id"]
        .as_str()
        .unwrap_or_else(|| panic!("a session id: {answer}"))
        .to_string()
}

/// A session created with the SDK token of the Manager's task is not a
/// Manager session: a sub-session, whose own contract names the caller
/// `sub-session`, and a branch, which has no contract of its own (both
/// asserted). Neither is launched with the credential, and each one's own
/// session token is refused on the Manager's conversations. The task graph
/// and the operations create theirs as sub-sessions, by the same function.
///
/// Falsifying mutations: accept a session's own contract whatever its caller
/// (the sub-session), or its task's contract (the branch).
#[test]
fn a_session_the_managers_task_creates_through_the_sdk_is_not_a_manager_session() {
    run_large("manager-task-sdk", || async {
        let mut findings = Findings::default();
        let hub = Hub::start(HubSpec::new(Shape::MultiTenant)).await;
        let db = database_of(&hub);
        let manager = manager_session_of(&hub, ORG_A).await;
        let task = task_of(&db, &manager).await;
        let sub_session = sdk_session(
            &hub,
            ORG_A,
            &task,
            &format!("/tasks/{task}/sub-sessions"),
            &json!({
                "role": "implementation",
                "prompt": "a part of the work",
                "agent": "codex",
                "parentSessionIds": [manager],
            }),
        )
        .await;
        let snapshot = snapshot_of(&hub, ORG_A, &manager).await;
        let branch = sdk_session(
            &hub,
            ORG_A,
            &task,
            &format!("/sessions/{manager}/branch"),
            &json!({
                "snapshotId": snapshot,
                "name": "a-reviewers-branch",
                "injectedMessage": "review the change",
                "role": "reviewer",
                "agent": "codex",
            }),
        )
        .await;
        let issuer = Arc::clone(&hub.harness.as_ref().expect("an in-process hub").sdk_tokens);
        for (what, session, own_contract) in [
            ("the sub-session", &sub_session, Some("sub-session")),
            ("the SDK's branch", &branch, None),
        ] {
            assert_eq!(task_of(&db, session).await, task, "vacuity: {what}'s task");
            let kind: Option<String> = sqlx::query_scalar(
                "SELECT caller_kind FROM execution_contracts WHERE session_id = ?",
            )
            .bind(session)
            .fetch_optional(db.pool())
            .await
            .expect("read the session's own contract");
            assert_eq!(kind.as_deref(), own_contract, "vacuity: {what}'s contract");
            let names = credential_names(&hub, ORG_A, session).await;
            findings.check(names.is_empty(), || {
                format!("{what} is launched with {names:?}")
            });
            let token = issuer.mint_session_capability_token(session, &[]).expect("mint");
            let (status, answer) = with_session_token(
                &hub.client,
                reqwest::Method::GET,
                hub.url("/manager/conversations"),
                &token,
                None,
            )
            .await;
            findings.check(
                status == 403 && answer.contains("is not a session of the workspace's Manager"),
                || format!("{what}'s own token answers {status}: {answer}"),
            );
        }
        findings.finish();
    });
}

/// The consent check takes no session that joined the Manager's task for the
/// Manager: an act with a credential that names one is refused because its
/// session is not a Manager session, before the target's consent is looked at.
/// The same act of the Manager's own is refused for the missing consent. The
/// credential is minted here as the server mints one; no launch gives an added
/// session any.
///
/// Falsifying mutation: recognize a Manager session by its task's contract in
/// `data_auth::manager_session` and the refusal names the consent instead.
#[test]
fn a_credential_naming_an_added_session_is_not_the_managers() {
    run_large("manager-task-added-consent", || async {
        let mut findings = Findings::default();
        let hub = Hub::start(HubSpec::new(Shape::MultiTenant)).await;
        let manager = manager_session_of(&hub, ORG_A).await;
        let worker = worker_session(&hub, ORG_A).await;
        let mut callers = Box::pin(sessions_added_to(&hub, ORG_A, &manager)).await;
        callers.push(("the Manager's own session", manager.clone()));
        for (what, session) in callers {
            let token = mint_manager_jwt_with(
                hub.server_config.as_ref().expect("the hub's configuration"),
                &owner_of(ORG_A),
                &TenantContext::new(TenantId::new(ORG_A).unwrap()),
                &session,
                Duration::from_secs(600),
            )
            .expect("mint a credential");
            let response = hub
                .client
                .post(hub.url(&format!("/sessions/{worker}/prompt")))
                .bearer_auth(&token)
                .json(&json!({ "prompt": "please continue" }))
                .send()
                .await
                .expect("the prompt route answers");
            let status = response.status().as_u16();
            let answer = response.text().await.unwrap_or_default();
            let expected = if session == manager {
                "has not given the Manager its consent"
            } else {
                "which is not a Manager session of this server"
            };
            findings.check(status == 403 && answer.contains(expected), || {
                format!("{what}: {status}, expected a 403 saying {expected:?}: {answer}")
            });
        }
        findings.finish();
    });
}

/// Write `session` (none: the task `task` itself) a contract that is a copy of
/// `from`'s, for the launch caller `kind`: a state no route produces.
async fn copy_contract(
    db: &ah_local_db::Database,
    from: &str,
    session: Option<&str>,
    task: &str,
    kind: &str,
) {
    let written = sqlx::query(
        "INSERT INTO execution_contracts \
           (org_id, contract_id, team_key, digest, document, origins, caller_kind, caller_ref, \
            task_id, session_id, request_digest, principal, scope_workspace, created_at) \
         SELECT org_id, ?, team_key, digest, document, origins, ?, caller_ref, ?, ?, ?, \
                principal, scope_workspace, created_at \
           FROM execution_contracts WHERE session_id = ?",
    )
    .bind(format!("ctr_{}", uuid::Uuid::new_v4().simple()))
    .bind(kind.to_string())
    .bind(task.to_string())
    .bind(session.map(str::to_string))
    // As a launch that records its sessions stores one.
    .bind(session.is_none().then(|| format!("sha256:{}", "0".repeat(64))))
    .bind(from.to_string())
    .execute(db.pool())
    .await
    .expect("copy a contract")
    .rows_affected();
    assert_eq!(written, 1, "vacuity: {from} has a contract to copy");
}

/// What the record must say. A Manager's launch leaves its session a contract
/// of its own that names the launch caller `manager` and the launch's task,
/// and marks the task as one whose sessions are recorded. A session's own
/// contract for another caller, or one that names another task, does not make
/// it a Manager session, in the Manager's task or not. Those two are written
/// to the database directly: no route gives a session either.
///
/// Falsifying mutations: accept a session's own contract whatever its caller;
/// accept one of another task; store no request digest for a Manager's launch.
#[test]
fn only_a_record_of_the_managers_launch_of_its_own_task_counts() {
    run_large("manager-session-record", || async {
        let mut findings = Findings::default();
        let hub = Hub::start(HubSpec::new(Shape::MultiTenant)).await;
        let db = database_of(&hub);
        let manager = manager_session_of(&hub, ORG_A).await;
        let task = task_of(&db, &manager).await;
        let recorded: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM execution_contracts \
             WHERE session_id = ? AND task_id = ? AND caller_kind = 'manager'",
        )
        .bind(&manager)
        .bind(&task)
        .fetch_one(db.pool())
        .await
        .expect("count the Manager's records");
        findings.check(recorded == 1, || {
            format!("the Manager's launch left its session {recorded} records")
        });
        let marked: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM execution_contracts \
             WHERE task_id = ? AND session_id IS NULL AND request_digest IS NOT NULL",
        )
        .bind(&task)
        .fetch_one(db.pool())
        .await
        .expect("count the task's contract");
        findings.check(marked == 1, || {
            "the Manager's task is not marked as one whose sessions are recorded".to_string()
        });

        let other_caller = add_session(&hub, ORG_A, &task, json!({})).await;
        copy_contract(&db, &manager, Some(&other_caller), &task, "sub-session").await;
        let names = credential_names(&hub, ORG_A, &other_caller).await;
        findings.check(names.is_empty(), || {
            format!("a session recorded for the caller `sub-session` is launched with {names:?}")
        });

        let worker = worker_session(&hub, ORG_A).await;
        copy_contract(&db, &manager, Some(&worker), &task, "manager").await;
        let names = credential_names(&hub, ORG_A, &worker).await;
        findings.check(names.is_empty(), || {
            format!("a session whose record names another task is launched with {names:?}")
        });
        findings.finish();
    });
}

/// Leave `task` and its session `manager` as a server from before the records
/// left them: no record of the session, no digest of the launch's request.
async fn before_the_records(db: &ah_local_db::Database, task: &str, manager: &str) {
    for trigger in [
        "execution_contracts_no_update",
        "execution_contracts_no_delete",
    ] {
        // An earlier call may have dropped it.
        execute(db, &format!("DROP TRIGGER IF EXISTS {trigger}"), &[]).await;
    }
    execute(
        db,
        "DELETE FROM execution_contracts WHERE session_id = ?",
        &[manager],
    )
    .await;
    let unmarked = execute(
        db,
        "UPDATE execution_contracts SET request_digest = NULL \
         WHERE task_id = ? AND session_id IS NULL AND caller_kind = 'manager'",
        &[task],
    )
    .await;
    assert_eq!(unmarked, 1, "vacuity: the Manager's task has a contract");
}

/// A single-user hub whose organization's owner signs in with a JWT, which
/// the Manager's credential needs.
async fn single_user_hub() -> Hub {
    Hub::start(HubSpec {
        single_user_jwt: true,
        ..HubSpec::new(Shape::SingleUser)
    })
    .await
}

/// Store what the database recorded of `session` as its placement on an
/// executor, now, and nothing else: the times of its events are removed.
async fn recorded_by_its_placement_alone(db: &ah_local_db::Database, org: &str, session: &str) {
    execute(
        db,
        "DELETE FROM session_events WHERE session_id = ?",
        &[session],
    )
    .await;
    let now = chrono::Utc::now().to_rfc3339();
    execute(
        db,
        "INSERT INTO hosted_executor_assignments \
           (session_id, org_id, executor_id, executor_session_id, command_id, request_payload, \
            assigned_at, updated_at) \
         VALUES (?, ?, 'an-executor', 'its-session', ?, '{}', ?, ?)",
        &[session, org, &format!("command-of-{session}"), &now, &now],
    )
    .await;
}

/// On a single-user server a Manager launched before the server recorded its
/// sessions stays one after an upgrade, and nothing else becomes one:
///
/// * the task's first session, seen as the launch was admitted, is the
///   Manager's, whether its first event or its placement on an executor (a
///   single-user server can place its Manager) shows when it was stored; a
///   session added since is not;
/// * an ordinary task's session, first of its task too, is not;
/// * a task marked as recording its sessions is judged by the records alone,
///   so a launch that stopped before writing one leaves no Manager session;
/// * when the Manager's session is gone, the added session that is then the
///   first is still not the Manager's: the database first saw it long after
///   the launch.
///
/// The earlier server's rows, the placement, the removed session and the
/// passage of time are written to the database directly.
///
/// Falsifying mutations, one for each condition: skip the caller, the digest,
/// the first-session or the time check, or do not read the placement.
#[test]
fn a_manager_launched_before_the_records_stays_one_on_a_single_user_server() {
    run_large("manager-session-upgrade", || async {
        let mut findings = Findings::default();
        let hub = single_user_hub().await;
        let org = default_org();
        let db = database_of(&hub);
        let manager = manager_session_of(&hub, org).await;
        let task = task_of(&db, &manager).await;
        let added = add_session(&hub, org, &task, json!({})).await;
        let ordinary = worker_session(&hub, org).await;
        before_the_records(&db, &task, &manager).await;

        let names = credential_names(&hub, org, &manager).await;
        findings.check(names.iter().any(|name| name == MANAGER_JWT_ENV), || {
            format!("the Manager from before the records is launched with {names:?}")
        });
        for (what, session) in [
            ("a session added to that Manager's task", &added),
            ("an ordinary task's session", &ordinary),
        ] {
            let names = credential_names(&hub, org, session).await;
            findings.check(names.is_empty(), || {
                format!("{what} is launched with {names:?}")
            });
        }

        // The same rows, in a task whose launch records its sessions.
        let task_contract = "WHERE task_id = ? AND session_id IS NULL";
        execute(
            &db,
            &format!("UPDATE execution_contracts SET request_digest = 'sha256:0' {task_contract}"),
            &[&task],
        )
        .await;
        let names = credential_names(&hub, org, &manager).await;
        findings.check(names.is_empty(), || {
            format!("an unrecorded session of a recording launch is launched with {names:?}")
        });

        // The earlier task again, its Manager placed on an executor.
        execute(
            &db,
            &format!("UPDATE execution_contracts SET request_digest = NULL {task_contract}"),
            &[&task],
        )
        .await;
        recorded_by_its_placement_alone(&db, org, &manager).await;
        let names = credential_names(&hub, org, &manager).await;
        findings.check(names.iter().any(|name| name == MANAGER_JWT_ENV), || {
            format!("the placed Manager from before the records is launched with {names:?}")
        });

        // Launched an hour before the added session was first seen, its own
        // session gone.
        let hour_ago = (chrono::Utc::now() - chrono::Duration::hours(1)).to_rfc3339();
        execute(
            &db,
            &format!("UPDATE execution_contracts SET created_at = ? {task_contract}"),
            &[&hour_ago, &task],
        )
        .await;
        execute(
            &db,
            "DELETE FROM task_launch_params WHERE session_id = ?",
            &[&manager],
        )
        .await;
        execute(
            &db,
            "INSERT INTO session_events (session_id, seq, kind, payload, created_at) \
             SELECT ?, COALESCE(MAX(seq), 0) + 1, 'status', '{}', ? \
               FROM session_events WHERE session_id = ?",
            &[&added, &chrono::Utc::now().to_rfc3339(), &added],
        )
        .await;
        let names = credential_names(&hub, org, &added).await;
        findings.check(names.is_empty(), || {
            format!("the first session left, added an hour later, is launched with {names:?}")
        });
        findings.finish();
    });
}

/// The twin on a multi-tenant server: the same rows make no session a Manager
/// session. Its credential, and what its own session token opens, come back
/// with the Manager's next launch.
///
/// Falsifying mutation: apply the rule for earlier launches whatever the
/// deployment mode and the Manager is launched with `AH_JWT`.
#[test]
fn a_manager_launched_before_the_records_is_ordinary_on_a_multi_tenant_server() {
    run_large("manager-session-upgrade-tenants", || async {
        let mut findings = Findings::default();
        let hub = Hub::start(HubSpec::new(Shape::MultiTenant)).await;
        let db = database_of(&hub);
        let manager = manager_session_of(&hub, ORG_A).await;
        let task = task_of(&db, &manager).await;
        let names = credential_names(&hub, ORG_A, &manager).await;
        findings.check(names.iter().any(|name| name == MANAGER_JWT_ENV), || {
            format!("vacuity: the recorded Manager is launched with {names:?}")
        });
        before_the_records(&db, &task, &manager).await;
        let names = credential_names(&hub, ORG_A, &manager).await;
        findings.check(names.is_empty(), || {
            format!("the Manager from before the records is launched with {names:?}")
        });
        let token = hub
            .harness
            .as_ref()
            .expect("an in-process hub")
            .sdk_tokens
            .mint_session_capability_token(&manager, &[])
            .expect("mint");
        let (status, answer) = with_session_token(
            &hub.client,
            reqwest::Method::GET,
            hub.url("/manager/conversations"),
            &token,
            None,
        )
        .await;
        findings.check(
            status == 403 && answer.contains("is not a session of the workspace's Manager"),
            || format!("its own token answers {status}: {answer}"),
        );
        findings.finish();
    });
}

/// A session added to the Manager's task and placed on the same executor is
/// dispatched without the Manager's credential; the Manager's own session
/// beside it is dispatched with it. The hub is the hosted one on PostgreSQL.
///
/// Falsifying mutations: dispatch by the task's contract and the added session
/// is delivered `AH_JWT`; record no placed session and the Manager's is not.
#[test]
fn a_session_added_to_the_managers_task_is_dispatched_without_its_credential() {
    run_large("manager-task-added-remote", || async {
        let mut findings = Findings::default();
        let (hub, tenants, control) = hosted_pg_hub::start_with_control(1, true).await;
        let tenant = &tenants[0];
        let manager = remote_manager_session(&hub, tenant).await;
        let task: String =
            sqlx::query_scalar("SELECT CAST(task_id AS TEXT) FROM public.sessions WHERE id = $1")
                .bind(&manager)
                .fetch_one(&control.admin)
                .await
                .expect("the Manager's task");
        let added = add_session(&hub, &tenant.org_id, &task, json!({})).await;
        let delivered = delivered_by_session(&control, tenant, 2, DUE).await;
        match delivered.get(&added) {
            Some((_, env)) => findings.check(
                value_of(env, MANAGER_JWT_ENV).is_none()
                    && value_of(env, API_BASE_URL_ENV).is_none(),
                || {
                    format!(
                        "the added session was delivered {:?}",
                        env.iter().map(|(key, _)| key.as_str()).collect::<Vec<_>>()
                    )
                },
            ),
            None => findings.check(false, || {
                format!("the added session {added} was never dispatched")
            }),
        }
        findings.check(
            delivered
                .get(&manager)
                .is_some_and(|(_, env)| value_of(env, MANAGER_JWT_ENV).is_some()),
            || "the Manager's own session was delivered no credential".to_string(),
        );
        drop(control);
        findings.finish();
    });
}

/// A placed Manager session from before the records is dispatched again
/// without the Manager's credential: a hosted server has many tenants, so the
/// record alone decides, and the credential comes back at the next launch. The
/// earlier server's rows are written by the database's owner.
///
/// Falsifying mutation: apply the rule for earlier launches whatever the
/// deployment mode and the recovered dispatch carries `AH_JWT`.
#[test]
fn a_placed_manager_from_before_the_records_is_dispatched_no_credential() {
    run_large("manager-session-upgrade-remote", || async {
        let mut findings = Findings::default();
        let (hub, tenants, mut control) = hosted_pg_hub::start_with_control(1, true).await;
        let tenant = &tenants[0];
        let manager = remote_manager_session(&hub, tenant).await;
        let first_payload = queued_payload(&control, &manager).await;
        for statement in [
            "ALTER TABLE public.execution_contracts DISABLE TRIGGER USER".to_string(),
            format!("DELETE FROM public.execution_contracts WHERE session_id = '{manager}'"),
            "UPDATE public.execution_contracts SET request_digest = NULL \
             WHERE caller_kind = 'manager'"
                .to_string(),
            "ALTER TABLE public.execution_contracts ENABLE TRIGGER USER".to_string(),
        ] {
            sqlx::query(&statement)
                .execute(&control.admin)
                .await
                .unwrap_or_else(|error| panic!("{statement}: {error}"));
        }
        control.restart_fresh().await;
        await_redispatch(&control, &manager, &first_payload).await;
        let mut delivered = delivered_by_session(&control, tenant, 1, DUE).await;
        let Some((_, env)) = delivered.remove(&manager) else {
            panic!("the recovered Manager session {manager} never reached its executor");
        };
        findings.check(
            value_of(&env, MANAGER_JWT_ENV).is_none() && value_of(&env, API_BASE_URL_ENV).is_none(),
            || {
                format!(
                    "the recovered Manager session was delivered {:?}",
                    env.iter().map(|(key, _)| key.as_str()).collect::<Vec<_>>()
                )
            },
        );
        drop(hub);
        drop(control);
        findings.finish();
    });
}

/// A task the Manager's launch was admitted for, on the resume hub, with
/// `manager` (an archived session bound to the Manager's launch contract) in
/// it: the task's id. The hub launches no Manager of its own, so the task and
/// its contract are written directly.
async fn managers_task(hub: &ResumeHub, manager: &str) -> String {
    let task = uuid::Uuid::new_v4().to_string();
    ah_local_db::TaskStore::for_database(hub.db.as_ref(), &TenantContext::default())
        .create(&ah_local_db::CreateTaskParams {
            id: Some(ah_local_db::TaskId(task.clone())),
            prompt: "the Manager's task".to_string(),
            workspace_path: None,
            created_by_user_id: None,
        })
        .await
        .expect("create the Manager's task");
    copy_contract(&hub.db, manager, None, &task, "manager").await;
    move_into(hub, manager, &task).await;
    task
}

/// Make `session` a session of `task`.
async fn move_into(hub: &ResumeHub, session: &str, task: &str) {
    let moved = execute(
        &hub.db,
        "UPDATE sessions SET task_id = ? WHERE id = ?",
        &[task, session],
    )
    .await;
    assert_eq!(moved, 1, "vacuity: {session} is a session of the hub");
}

/// The continuation of a session that was only added to the Manager's task is
/// sent no credential, though its task's contract is the Manager's.
///
/// Falsifying mutation: test the source of a resume by its task's contract and
/// the continuation is delivered `AH_JWT`.
#[test]
fn a_resumed_session_added_to_the_managers_task_gets_no_credential() {
    run_large("manager-resume-added", || async {
        let mut findings = Findings::default();
        let hub = ResumeHub::start().await;
        let manager = hub.archived_session("resume-manager-of-the-task").await;
        ah_rest_server::test_harness::record_manager_launch(&hub.db, &manager, "evaluation")
            .await
            .expect("bind the Manager's session to its launch contract");
        let task = managers_task(&hub, &manager).await;
        let added = hub.archived_session("resume-added-to-the-task").await;
        move_into(&hub, &added, &task).await;
        let gateway = hub.enroll_executor("resume-executor", RESUME_WITH_CREDENTIALS).await;
        hub.resume_on(&added, "resume-executor").await;
        let (command_id, request) = hub.claim_resume(&gateway, "resume-executor").await;
        findings.check(
            request.get("credential_reference").is_none() && !hub.has_grant(&command_id).await,
            || format!("the added session's continuation was sent a credential: {request}"),
        );
        findings.finish();
    });
}

/// The approved resume of a Manager session is the one continuation that gets
/// the credential, and its effect ends there: the token names the source, and
/// the continuation is not a Manager session itself. Its own session token is
/// refused on the Manager's conversation routes, and a continuation of it gets
/// no credential. Each holds for a continuation without a task, as the route
/// records it today, and for one recorded in the Manager's task, where the
/// test puts it.
///
/// The last request is the control: with a Manager's record of its own, which
/// no route gives a continuation, the same token is admitted.
///
/// Falsifying mutations: recognize a Manager session by its task's contract in
/// `data_auth::manager_session` (the token is admitted), or test the source of
/// a resume by it (the second continuation gets `AH_JWT`): both show in the
/// Manager's task. Judge a continuation by the session it continues: both
/// checks fail without a task too. Name the continuation in the resumed token.
#[test]
fn the_continuation_of_a_manager_session_is_not_one_itself() {
    run_large("manager-resume-continuation", || async {
        let mut findings = Findings::default();
        for in_the_managers_task in [false, true] {
            Box::pin(check_continuation(in_the_managers_task, &mut findings)).await;
        }
        findings.finish();
    });
}

/// [`the_continuation_of_a_manager_session_is_not_one_itself`] for a
/// continuation without a task, or recorded in the Manager's.
async fn check_continuation(in_the_managers_task: bool, findings: &mut Findings) {
    let place = if in_the_managers_task {
        "in the Manager's task"
    } else {
        "without a task"
    };
    let hub = ResumeHub::start().await;
    let source = hub.archived_session("resume-manager-source").await;
    ah_rest_server::test_harness::record_manager_launch(&hub.db, &source, "evaluation")
        .await
        .expect("bind the source to the Manager's launch contract");
    let task = managers_task(&hub, &source).await;
    let gateway = hub.enroll_executor("resume-executor", RESUME_WITH_CREDENTIALS).await;
    let continuation = hub.resume_on(&source, "resume-executor").await;
    let (command_id, request) = hub.claim_resume(&gateway, "resume-executor").await;
    let env = hub.redeem("resume-executor", &command_id, &request).await;
    let named =
        value_of(&env, MANAGER_JWT_ENV).map(|token| claims_of(token)["ah_manager_session"].clone());
    findings.check(named == Some(json!(source)), || {
        format!("{place}: the resumed Manager's token names {named:?}, not the source {source}")
    });

    if in_the_managers_task {
        move_into(&hub, &continuation, &task).await;
    }
    let key = ah_rest_server::sdk_auth::SdkTokenKey::from_bytes(&RESUME_SDK_TOKEN_KEY)
        .expect("the resume hub's SDK token key");
    let token = ah_rest_server::sdk_auth::SdkTokenIssuer::from_key(&key)
        .mint_session_capability_token(&continuation, &[])
        .expect("mint the continuation's session token");
    let conversations = format!("{}/api/v1/manager/conversations", hub.base);
    for (method, body) in [
        (reqwest::Method::GET, None),
        (
            reqwest::Method::POST,
            Some(json!({ "message": "a conversation of the continuation" })),
        ),
    ] {
        let (status, answer) = with_session_token(
            &hub.client,
            method.clone(),
            conversations.clone(),
            &token,
            body,
        )
        .await;
        findings.check(
            status == 403 && answer.contains("is not a session of the workspace's Manager"),
            || format!("{place}: the continuation's {method} answers {status}: {answer}"),
        );
    }

    hub.resume_on(&continuation, "resume-executor").await;
    let (command_id, request) = hub.claim_resume(&gateway, "resume-executor").await;
    findings.check(
        request.get("credential_reference").is_none() && !hub.has_grant(&command_id).await,
        || format!("{place}: the continuation's own continuation was sent a credential: {request}"),
    );

    ah_rest_server::test_harness::record_manager_launch(&hub.db, &continuation, "evaluation")
        .await
        .expect("bind the continuation to a launch contract");
    let (status, answer) = with_session_token(
        &hub.client,
        reqwest::Method::GET,
        conversations,
        &token,
        None,
    )
    .await;
    findings.check(!matches!(status, 401 | 403), || {
        format!("{place}: the control: the token of a recorded session answers {status}: {answer}")
    });
}

/// The sessions and executor commands of `hub`.
async fn sessions_and_commands(hub: &Hub) -> (i64, i64) {
    let db = database_of(hub);
    let mut counts = Vec::new();
    for table in ["sessions", "commands"] {
        let count: i64 = sqlx::query_scalar(&format!("SELECT COUNT(*) FROM {table}"))
            .fetch_one(db.pool())
            .await
            .unwrap_or_else(|error| panic!("count {table}: {error}"));
        counts.push(count);
    }
    (counts[0], counts[1])
}

/// `POST /sessions/{session}/continuations/launch` as `role` of ORG_A, and
/// whether it created a session or sent an executor anything.
async fn continuation_as(hub: &Hub, session: &str, role: &str) -> (u16, String, bool) {
    let before = sessions_and_commands(hub).await;
    let response = hub
        .client
        .post(hub.url(&format!("/sessions/{session}/continuations/launch")))
        .bearer_auth(bearer_as(ORG_A, &format!("a-{role}"), role))
        .json(&json!({ "executor": "an-executor", "agent": "claude-code", "prompt": "go on" }))
        .send()
        .await
        .expect("the continuation route answers");
    let status = response.status().as_u16();
    let answer = response.text().await.unwrap_or_default();
    let created = sessions_and_commands(hub).await != before;
    (status, answer, created)
}

/// The Manager's session belongs to the organization and to no team, so a
/// plain member cannot name it on the continuation route of a multi-tenant
/// server: the answer is the one for a session that does not exist, and
/// nothing is created or sent. The member has a role of the organization's own
/// that may change things (a `viewer` is refused before any route)
/// and no workspace grant; a member whose grant gives a workspace role of
/// operator or higher is not this case.
///
/// Falsifying mutation: let every organization role address an
/// organization-level session and the answer is no longer `404`.
#[test]
fn a_member_without_a_grant_cannot_continue_the_managers_session() {
    let (tell, told) = std::sync::mpsc::channel();
    run_large("manager-continuation-member", move || async move {
        let hub = Hub::start(HubSpec {
            resolved_roles: true,
            ..HubSpec::new(Shape::MultiTenant)
        })
        .await;
        let manager = manager_session_of(&hub, ORG_A).await;
        let answered = continuation_as(&hub, &manager, "member").await;
        tell.send(answered).expect("the test waits for the answer");
    });
    let (status, answer, created) = told.recv().expect("the scenario sent its answer");
    assert_eq!(status, 404, "a member's continuation: {answer}");
    assert!(!created, "a refused continuation created something");
}

/// What the continuation route answers an organization operator for the
/// Manager's session on a multi-tenant server now: the operator may address
/// the session, and the server places no continuation there (`503`), so
/// nothing is created or sent.
#[test]
fn the_continuation_route_answers_an_operator_that_it_places_none() {
    run_large("manager-continuation-operator", || async {
        let hub = Hub::start(HubSpec {
            resolved_roles: true,
            ..HubSpec::new(Shape::MultiTenant)
        })
        .await;
        let manager = manager_session_of(&hub, ORG_A).await;
        let (status, answer, created) = continuation_as(&hub, &manager, "operator").await;
        assert_eq!(status, 503, "an operator's continuation: {answer}");
        assert!(!created, "an unavailable continuation created something");
    });
}
