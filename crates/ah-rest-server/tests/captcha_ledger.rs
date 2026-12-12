// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The captcha spend ledger on the server (`ah_rest_server::captcha_ledger`;
//! `specs/Browser-Automation/Browser-Command.md` § "Solving a captcha", steps
//! 3 to 5; milestone AQ12).
//!
//! # What is real
//!
//! Each "daemon" is a real `ah-rest-server` over HTTP on loopback, with its
//! own user configuration file; two daemons share one SQLite database file,
//! as the daemons of one organization share the server's database. A browser
//! helper's calls are made exactly as `ah browser internal-run` makes them:
//! registered with the daemon (`HandoffHosts::register_helper`, as the
//! daemon's browser hosts do before they start a helper) and attested with
//! that registration's key. The ledger, the grants, the sessions and their
//! owners are rows of that database. The organization's configuration is a
//! fragment of its database layer.
//!
//! # What is not
//!
//! The person's grant of the captcha capability is written as the grant
//! record the person's `POST /capability-grants` writes; the person's
//! presence for the re-enable is the tests' scripted one
//! (`common/person_presence.rs`). No captcha provider is called: these tests
//! stop at the ledger (the helper's side is in `ah-cli`'s `browser_captcha`
//! and `browser_handoff` tests).

#[path = "common/failure_log.rs"]
mod failure_log;
#[path = "common/person_presence.rs"]
mod person_presence;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::{
    CaptchaLedgerStore, ConfigFragmentsStore, FragmentScope, NewConfigFragment, TenantContext,
};
use ah_rest_api_contract::{
    Capability, CapabilityGrantDocument, CapabilityLimits, CreateTaskRequest, GrantSpec,
    OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
};
use ah_rest_server::captcha_ledger::{
    HELPER_ID_HEADER, HELPER_MAC_HEADER, RESERVATIONS_PATH, ReservationAnswer, SETTLEMENTS_PATH,
    SettlementAnswer, ledger_month, request_message, resolve_provider_reporting,
};
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::state::AppState;
use ah_rest_server::{Server, ServerConfig};
use failure_log::FailureLog;
use serde_json::{Value, json};

const SITE: &str = "captcha.example.invalid";
const PROVIDER: &str = "fixture-solver";
const MAX_COST: u64 = 100;

fn org_id() -> String {
    TenantContext::default().org_id().as_str().to_string()
}

/// One daemon: a real server on loopback over `database`, its user's
/// configuration at `user_config`.
struct Daemon {
    base: String,
    state: AppState,
    http: reqwest::Client,
}

impl Daemon {
    async fn start(database: &Path, user_config: Option<PathBuf>) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let config = ServerConfig {
            bind_addr: listener.local_addr().expect("addr"),
            database_path: database.to_string_lossy().to_string(),
            user_config_path: user_config,
            ..ServerConfig::default()
        };
        let mut state = DefaultServerDependencies::new_read_only(config.clone())
            .await
            .expect("deps")
            .into_state();
        state.person_credentials = person_presence::ScriptedPresence::confirming().credentials();
        let server = Server::with_state(config, state.clone()).await.expect("server");
        let bound = server.bind_with_listener(listener).await.expect("bind server");
        let base = format!("http://{}", bound.local_addr());
        tokio::spawn(async move {
            let _ = bound.serve().await;
        });
        let http = reqwest::Client::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        while !http
            .get(format!("{base}/api/v1/healthz"))
            .send()
            .await
            .is_ok_and(|r| r.status().is_success())
        {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the daemon did not start"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Self { base, state, http }
    }

    /// A session of a task `user` created, holding the captcha capability
    /// for [`SITE`] with no cancel window (a person's grant record).
    async fn granted_session(&self, user: &str) -> String {
        let tenant = TenantContext::default();
        let task = format!("task-{}", uuid::Uuid::new_v4().simple());
        ah_local_db::TaskStore::new(self.state.db.pool(), &tenant)
            .create(&ah_local_db::CreateTaskParams {
                id: Some(ah_local_db::TaskId(task.clone())),
                prompt: "acquire servers".to_string(),
                workspace_path: None,
                created_by_user_id: Some(user.to_string()),
            })
            .await
            .expect("the task");
        let store = &self.state.session_store;
        let seed = store.create_session(&task_request()).await.expect("create session");
        let mut internal = store.get_session(&seed[0]).await.unwrap().expect("seed session");
        internal.session.id = format!("ses-{}", uuid::Uuid::new_v4().simple());
        let session = internal.session.id.clone();
        store
            .insert_session(internal, Some(task), None)
            .await
            .expect("insert the session");
        let document = CapabilityGrantDocument {
            spec: GrantSpec {
                capability: Capability::SolveCaptcha,
                limits: CapabilityLimits {
                    sites: vec![SITE.to_string()],
                    ..CapabilityLimits::default()
                },
                cancel_window_seconds: Some(0),
                expires_at: None,
                duration_seconds: None,
                deny: false,
            },
            granted_by: "fixture-person".to_string(),
            source: None,
            uses: Vec::new(),
            audit: Vec::new(),
        };
        ah_local_db::LoginRequestStore::new(self.state.db.as_ref(), &tenant)
            .create_approval(&ah_local_db::CreateApprovalRequestParams {
                kind: ah_local_db::RequestKind::CapabilityGrant,
                task_id: None,
                session_id: Some(session.clone()),
                owner: Some("fixture-person".to_string()),
                approval: serde_json::to_value(&document).expect("grant"),
                expires_at: None,
            })
            .await
            .expect("the grant");
        session
    }

    /// A helper of `session`, registered as the daemon registers the
    /// helpers it starts.
    fn helper(&self, session: &str) -> Helper {
        let registration = self.state.handoff_hosts.register_helper(&org_id(), session);
        Helper {
            base: self.base.clone(),
            http: self.http.clone(),
            session: session.to_string(),
            id: registration.id.clone(),
            key: hex::decode(registration.key_hex.as_str()).expect("key"),
            _registration: Arc::new(registration),
        }
    }
}

/// A browser helper's side of the ledger calls.
#[derive(Clone)]
struct Helper {
    base: String,
    http: reqwest::Client,
    session: String,
    id: String,
    key: Vec<u8>,
    _registration: Arc<ah_rest_server::handoff_hosts::HelperRegistration>,
}

impl Helper {
    async fn post(&self, path: &str, body: &Value, key: &[u8]) -> reqwest::Response {
        let body = serde_json::to_vec(body).expect("body");
        let mac = ah_notification_routing::session_handoff::host_attestation(
            key,
            &org_id(),
            &self.session,
            &request_message(path, &body),
        );
        self.http
            .post(format!("{}{path}", self.base))
            .header(HELPER_ID_HEADER, &self.id)
            .header(HELPER_MAC_HEADER, mac)
            .header("content-type", "application/json")
            .body(body)
            .send()
            .await
            .expect("the daemon answers")
    }

    async fn reserve(&self) -> ReservationAnswer {
        let attempt = format!("captcha-{}", uuid::Uuid::new_v4());
        let response = self
            .post(
                RESERVATIONS_PATH,
                &json!({ "site": SITE, "attemptId": attempt }),
                &self.key,
            )
            .await;
        assert!(
            response.status().is_success(),
            "reserve: {}",
            response.status()
        );
        response.json().await.expect("the answer")
    }

    async fn settle(&self, reservation_id: &str, cost: u64) -> SettlementAnswer {
        let response = self
            .post(
                SETTLEMENTS_PATH,
                &json!({ "reservationId": reservation_id, "costMinor": cost, "attemptId": "a" }),
                &self.key,
            )
            .await;
        assert!(
            response.status().is_success(),
            "settle: {}",
            response.status()
        );
        response.json().await.expect("the answer")
    }
}

fn task_request() -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "initial".into(),
        repo: RepoConfig {
            mode: RepoMode::None,
            url: None,
            branch: None,
            commit: None,
        },
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Local,
            devcontainer_path: None,
            resources: None,
        },
        workspace: None,
        workspace_path: None,
        working_copy_mode: None,
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".into(),
            },
            model: "sonnet".into(),
            count: 1,
            settings: HashMap::new(),
            display_name: Some("sonnet".into()),
            acp_stdio_launch_command: None,
            tier: None,
        }],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: None,
        extensions: None,
        manager: None,
        labels: HashMap::new(),
        webhooks: Vec::new(),
        fleet: None,
        from_snapshot: None,
        context_files: None,
        task_context_files: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
        requires: Vec::new(),
        origin: None,
        sub_session_launch: None,
        priority: None,
        origin_front_end: None,
        allowed_tools: None,
        completion_criteria: None,
    }
}

/// The organization's database layer names the provider and the caps in
/// `caps` (`monthly-cap-minor`, `monthly-cap-per-user-minor`).
async fn organization_configures(daemon: &Daemon, caps: Value) {
    let mut section = json!({
        "provider": PROVIDER,
        "adapter": "http",
        "url": "http://127.0.0.1:9/solve",
        "currency": "USD",
        "max-cost-per-solve-minor": MAX_COST,
    });
    for (key, value) in caps.as_object().expect("caps") {
        section[key] = value.clone();
    }
    ConfigFragmentsStore::new(daemon.state.db.pool())
        .upsert_fragment(
            &org_id(),
            &NewConfigFragment {
                scope: FragmentScope::Org,
                scope_key: String::new(),
                fragment_name: "organization".to_string(),
                document: json!({ "captcha-solver": section }),
                enforced: Vec::new(),
                updated_by: None,
            },
        )
        .await
        .expect("the organization's layer");
}

/// A user's configuration file with `[captcha-solver]` keys `toml`.
fn user_config(dir: &Path, name: &str, toml: &str) -> PathBuf {
    let path = dir.join(format!("{name}.toml"));
    std::fs::write(&path, format!("[captcha-solver]\n{toml}\n")).expect("user config");
    path
}

async fn spend(daemon: &Daemon, user: Option<&str>) -> ah_local_db::CaptchaSpend {
    CaptchaLedgerStore::new(daemon.state.db.pool())
        .spend(
            &org_id(),
            PROVIDER,
            "USD",
            &ledger_month(chrono::Utc::now()),
            user,
        )
        .await
        .expect("the ledger")
}

fn refusal(answer: &ReservationAnswer) -> Option<(&str, Option<&str>)> {
    match answer {
        ReservationAnswer::Refused { reason, cap, .. } => Some((reason, cap.as_deref())),
        ReservationAnswer::Reserved { .. } => None,
    }
}

/// Two users of one organization, on two daemons sharing the server's
/// database, reserve at once. The organization allows 1000 a month, each
/// user 600 (their own caps, each in their daemon's user layer); a solve
/// reserves 100. Exactly 10 are reserved whatever the order; every refusal
/// is `cap_reached` naming the cap it would pass; the sums pass neither cap.
/// A user's reservation that fits their own cap but not the organization's
/// is refused for the organization's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn captcha_reservation_fits_both_the_organization_and_the_user_cap() {
    let mut log = FailureLog::new("captcha-ledger", "fits-both-caps");
    let dir = tempfile::tempdir().expect("tempdir");
    let database = dir.path().join("server.sqlite");
    let first = Daemon::start(
        &database,
        Some(user_config(dir.path(), "user-a", "monthly-cap-minor = 600")),
    )
    .await;
    let second = Daemon::start(
        &database,
        Some(user_config(dir.path(), "user-b", "monthly-cap-minor = 600")),
    )
    .await;
    organization_configures(&first, json!({ "monthly-cap-minor": 1000 })).await;
    let a = first.helper(&first.granted_session("user-a").await);
    let b = second.helper(&second.granted_session("user-b").await);

    let mut tasks = Vec::new();
    for index in 0..24 {
        let helper = if index % 2 == 0 { a.clone() } else { b.clone() };
        tasks.push(tokio::spawn(async move { helper.reserve().await }));
    }
    let mut reserved = 0;
    let mut refusals = Vec::new();
    for task in tasks {
        let answer = task.await.expect("task");
        log.record(format_args!("{answer:?}"));
        match refusal(&answer) {
            None => reserved += 1,
            Some(refused) => refusals.push((refused.0.to_string(), refused.1.map(str::to_string))),
        }
    }
    let organization = spend(&first, None).await;
    let user_a = spend(&first, Some("user-a")).await;
    let user_b = spend(&second, Some("user-b")).await;
    log.record(format_args!(
        "{organization:?} {user_a:?} {user_b:?} {refusals:?}"
    ));
    assert_eq!(
        reserved, 10,
        "exactly the organization's cap, whatever the order"
    );
    assert!(organization.spent_minor <= 1000);
    assert!(user_a.spent_minor <= 600 && user_b.spent_minor <= 600);
    assert_eq!(
        organization.spent_minor,
        user_a.spent_minor + user_b.spent_minor
    );
    assert!(refusals.iter().all(|(reason, cap)| reason == "cap_reached"
        && matches!(cap.as_deref(), Some("organization" | "user"))));

    // The organization's cap is spent: a third user of the organization,
    // who has spent nothing of their own 600, asks on the second daemon. The
    // reservation fits their cap but not the organization's, and is refused
    // for the organization's.
    let c = second.helper(&second.granted_session("user-c").await);
    let answer = c.reserve().await;
    log.record(format_args!("user-c: {answer:?}"));
    assert_eq!(
        refusal(&answer),
        Some(("cap_reached", Some("organization"))),
        "{answer:?}"
    );
    assert_eq!(spend(&second, Some("user-c")).await.spent_minor, 0);
}

/// The organization caps each member at 300; one user set 500 for
/// themselves, the other 200. Each user's solves stop at the lower of the
/// two (3 and 2 solves of 100), and a per-member cap in a user's layer is
/// ignored and reported.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn captcha_reservation_applies_the_lower_of_the_member_and_the_user_cap() {
    let mut log = FailureLog::new("captcha-ledger", "lower-of-member-and-user");
    let dir = tempfile::tempdir().expect("tempdir");
    let database = dir.path().join("server.sqlite");
    let first = Daemon::start(
        &database,
        Some(user_config(dir.path(), "user-a", "monthly-cap-minor = 500")),
    )
    .await;
    let second = Daemon::start(
        &database,
        Some(user_config(
            dir.path(),
            "user-b",
            "monthly-cap-minor = 200\nmonthly-cap-per-user-minor = 1000",
        )),
    )
    .await;
    organization_configures(&first, json!({ "monthly-cap-per-user-minor": 300 })).await;
    let (_, ignored) = resolve_provider_reporting(&second.state, &org_id())
        .await
        .expect("the provider");
    log.record(format_args!("ignored={ignored:?}"));
    assert!(
        ignored
            .iter()
            .any(|m| m.contains("monthly-cap-per-user-minor in the user layer")),
        "{ignored:?}"
    );

    for (daemon, user, expected) in [(&first, "user-a", 3), (&second, "user-b", 2)] {
        let helper = daemon.helper(&daemon.granted_session(user).await);
        let mut reserved = 0;
        loop {
            let answer = helper.reserve().await;
            log.record(format_args!("{user}: {answer:?}"));
            match refusal(&answer) {
                None => reserved += 1,
                Some(refused) => {
                    assert_eq!(refused, ("cap_reached", Some("user")), "{user}");
                    break;
                }
            }
            assert!(reserved <= 10, "{user} was never refused");
        }
        assert_eq!(reserved, expected, "{user}");
    }
}

/// A settlement below the reservation, sent twice, is applied once: the
/// organization's and the user's spend equal one settlement.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn captcha_settlement_sent_twice_is_applied_once() {
    let mut log = FailureLog::new("captcha-ledger", "settle-once");
    let dir = tempfile::tempdir().expect("tempdir");
    let database = dir.path().join("server.sqlite");
    let daemon = Daemon::start(&database, None).await;
    organization_configures(&daemon, json!({ "monthly-cap-minor": 1000 })).await;
    let helper = daemon.helper(&daemon.granted_session("user-a").await);
    let ReservationAnswer::Reserved { reservation_id, .. } = helper.reserve().await else {
        panic!("reserved");
    };
    let first = helper.settle(&reservation_id, 40).await;
    let again = helper.settle(&reservation_id, 40).await;
    log.record(format_args!("{first:?} {again:?}"));
    assert_eq!(first.outcome, "settled");
    assert_eq!(again.outcome, "already_settled");
    for user in [None, Some("user-a")] {
        let spend = spend(&daemon, user).await;
        assert_eq!(spend.spent_minor, 40, "{user:?}");
        assert_eq!(spend.attempts, 1, "{user:?}");
    }
}

/// A reported cost above `max-cost-per-solve-minor` is counted and suspends
/// the provider for the organization: the next reservation is refused
/// `provider_suspended`, until a person holding `org.change` re-enables it
/// through `POST /api/v1/captcha-solvers/{provider}/reenable`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn captcha_overcharge_suspends_the_provider_for_the_month() {
    let mut log = FailureLog::new("captcha-ledger", "overcharge");
    let dir = tempfile::tempdir().expect("tempdir");
    let database = dir.path().join("server.sqlite");
    let daemon = Daemon::start(&database, None).await;
    organization_configures(&daemon, json!({ "monthly-cap-minor": 5000 })).await;
    let helper = daemon.helper(&daemon.granted_session("user-a").await);
    let ReservationAnswer::Reserved { reservation_id, .. } = helper.reserve().await else {
        panic!("reserved");
    };
    let settled = helper.settle(&reservation_id, 250).await;
    log.record(format_args!("{settled:?}"));
    assert!(settled.overcharged, "{settled:?}");
    assert_eq!(
        spend(&daemon, None).await.spent_minor,
        250,
        "the cost is counted"
    );
    let next = helper.reserve().await;
    assert_eq!(
        refusal(&next).map(|r| r.0),
        Some("provider_suspended"),
        "{next:?}"
    );

    // Re-enabling needs the person's credential: an API caller without it
    // is refused.
    let path = format!("{}/api/v1/captcha-solvers/{PROVIDER}/reenable", daemon.base);
    let anonymous = daemon.http.post(&path).json(&json!({})).send().await.expect("answer");
    assert!(!anonymous.status().is_success(), "{}", anonymous.status());
    let token = daemon
        .state
        .ui_auth
        .mint(ah_rest_server::data_auth::UiCredentialKind::GuiToken)
        .expect("the person's UI token");
    let reenabled = daemon
        .http
        .post(&path)
        .header("Authorization", format!("AhUiToken {token}"))
        .json(&json!({}))
        .send()
        .await
        .expect("answer");
    let status = reenabled.status();
    let body: Value = reenabled.json().await.unwrap_or(Value::Null);
    log.record(format_args!("reenable: {status} {body}"));
    assert!(status.is_success(), "{status} {body}");
    assert!(matches!(
        helper.reserve().await,
        ReservationAnswer::Reserved { .. }
    ));
}

/// A call no running helper attests, or one attested with another key, is
/// refused before anything is read or written.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn captcha_ledger_calls_need_a_registered_helper() {
    let dir = tempfile::tempdir().expect("tempdir");
    let database = dir.path().join("server.sqlite");
    let daemon = Daemon::start(&database, None).await;
    organization_configures(&daemon, json!({ "monthly-cap-minor": 1000 })).await;
    let helper = daemon.helper(&daemon.granted_session("user-a").await);
    let body = json!({ "site": SITE, "attemptId": "a" });
    let forged = helper.post(RESERVATIONS_PATH, &body, &[7; 32]).await;
    assert_eq!(forged.status(), reqwest::StatusCode::UNAUTHORIZED);
    let unattested = daemon
        .http
        .post(format!("{}{RESERVATIONS_PATH}", daemon.base))
        .json(&body)
        .send()
        .await
        .expect("answer");
    assert_eq!(unattested.status(), reqwest::StatusCode::UNAUTHORIZED);
    assert_eq!(spend(&daemon, None).await.attempts, 0);
}
