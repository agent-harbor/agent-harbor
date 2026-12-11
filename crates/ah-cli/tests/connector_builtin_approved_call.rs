// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Department SaaS Connectors **M4/M5**: "Execute an approved write-gated
//! call through the write functions", end to end. An approval of a call held
//! for a **built-in** connector (`stripe-finance`, `quickbooks-accounting`,
//! `xero-accounting`, `hubspot-crm`, `cms-social-publisher`, exactly as
//! `ah-lib` packages them) runs through the
//! real stdio executor (`ah extensions connector-call`, a new sandbox, the
//! call's broker binding the connector's `[[executor_credentials]]`) into the
//! real `ah-mcp-connector`, which runs the tool's write function because the
//! executor started it for this approved call
//! (`AH_CONNECTOR_APPROVED_CALL`, from the plan) and the call carries the
//! same key in `params._meta`; the provider receives the write once, with the
//! executor's write credential and, where the provider takes one, the
//! proposal id as its idempotency key (`specs/Department-SaaS-Connectors.md`
//! § Finance connector handlers, "Approved execution"; § Approval Proposals,
//! "The stdio executor").
//!
//! QuickBooks' reads take the same path (operator option 4, 2026-11-21: the
//! session holds no QuickBooks credential, § Finance connector handlers,
//! "QuickBooks: every call is an approved call"): an approved read runs once
//! with the executor's `qbo-write-oauth`, and its records reach the session
//! through the receipt, in the proposal artifact in its workspace and in the
//! REST `Proposal` (§ Approval Proposals, "What the session receives").
//! So do `cms-social-publisher`'s WordPress.com reads (operator option 2,
//! 2026-11-23: the session holds no WordPress.com credential, § Marketing and
//! CRM connector handlers, "WordPress.com: every call is an approved call"),
//! with the executor's `wordpress-com-write-oauth`.
//!
//! **M6** adds the legal and knowledge connectors' writes
//! (`approving_a_held_legal_write_runs_it_once_with_the_executor_credential`).
//! M6 S1 builds Notion's, M6 S2 PandaDoc's and M6 S3a DocuSign's (whose
//! approved call sends nothing until the per-tenant host template exists);
//! the Google Workspace slice adds its case to that test.
//!
//! What is real: the REST handlers over a real (in-memory) database, the
//! server's Extension store with its built-in catalog, the proposal store and
//! approver credential, the `ah` this crate builds (`AH_BIN`) running the
//! executor with the real Linux sandbox, a real vault under the test's
//! `AH_HOME` holding the executor credentials, the real egress broker, and the
//! production `ah-mcp-connector` (built by the nextest setup script
//! `build-workspace-bin-ah-mcp-connector`, which puts it beside that `ah`, as
//! every distribution ships it: operator decision S).
//!
//! What is a stand-in, and why: **the SaaS APIs are one loopback TLS server**
//! (`common/connector_saas.rs`) answering for `api.stripe.com`,
//! `quickbooks.api.intuit.com`, `api.xero.com`, `api.hubapi.com`, the
//! CMS/social hosts, `api.notion.com`, `api.pandadoc.com` and
//! `account.docusign.com` and recording every request,
//! because which credential and idempotency key reach the provider can only be
//! read off a receiver. Its answers are minimal provider-shaped JSON (a USD
//! charge for Stripe's currency check). The broker trusts its test root only
//! through `AH_CONNECTOR_BROKER_TEST_UPSTREAM_*`, which only the `ah` that
//! `cargo test` builds honours.
//!
//! Requires what every sandboxed test requires: unprivileged user namespaces,
//! slirp4netns, nftables in the sandbox and a delegated cgroup.

#![cfg(target_os = "linux")]
#![allow(clippy::disallowed_methods)]

#[path = "common/connector_saas.rs"]
mod connector_saas;

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;

use ah_cli::credentials::service_credentials::{ServiceCredentialInput, add_service_credential};
use ah_cli::credentials::service_oauth::profile_for;
use ah_credentials::CredentialsConfig;
use ah_rest_api_contract::{CreateProposalRequest, DecideProposalRequest, Proposal};
use ah_rest_server::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::handlers::proposals::{
    APPROVER_HEADER, approve_proposal, create_proposal, get_proposal, read_approver_token,
};
use ah_rest_server::middleware::tenant::RequestPrincipal;
use ah_rest_server::state::AppState;
use ah_vault::{ServiceCredentialKind, Vault};
use axum::extract::{Path as AxumPath, State};
use axum::http::HeaderMap;
use axum::{Extension, Json};
use connector_saas::{MockSaas, Recorded, Responder, leaks, now_unix};
use llm_api_proxy::mitm::generate_ca;
use serde_json::{Value, json};

const PASSPHRASE: &str = "m45-e2e-vault-passphrase";
const SESSION: &str = "m45-session";

/// One executor credential to seal: its name, vault service, kind, secret
/// (a static key or an OAuth access token) and the host it is released to.
struct Sealed {
    name: &'static str,
    service: &'static str,
    kind: ServiceCredentialKind,
    secret: &'static str,
    host: &'static str,
}

const STRIPE_WRITE_KEY: &str = "rk_live_M45+WRITE/stripe-executor=1";
const QUICKBOOKS_WRITE_TOKEN: &str = "qbo-M45+WRITE/quickbooks-executor=4";
const XERO_WRITE_TOKEN: &str = "xero-M45+WRITE/xero-executor=5";
const HUBSPOT_WRITE_TOKEN: &str = "pat-na1-M45+WRITE/hubspot-executor=2";
const WEBFLOW_WRITE_TOKEN: &str = "wf_M45+WRITE/webflow-executor=3";
const WORDPRESS_WRITE_TOKEN: &str = "wpcom-M45+WRITE/wordpress-executor=6";
const NOTION_WRITE_TOKEN: &str = "secret_M6+WRITE/notion-executor=7";
const NOTION_SESSION_TOKEN: &str = "secret_M6+READ/notion-session=8";
const PANDADOC_WRITE_TOKEN: &str = "pandadoc-M6+WRITE/pandadoc-executor=9";
const PANDADOC_SESSION_TOKEN: &str = "pandadoc-M6+READ/pandadoc-session=10";

/// Sets the process environment the in-process server (and the `ah` it
/// starts) runs with, and restores it when dropped. The tests of this file
/// are `serial(env)`.
struct EnvGuard(Vec<(&'static str, Option<OsString>)>);

impl EnvGuard {
    fn set(vars: Vec<(&'static str, Option<OsString>)>) -> Self {
        let mut previous = Vec::new();
        for (name, value) in vars {
            previous.push((name, std::env::var_os(name)));
            match value {
                Some(value) => unsafe { std::env::set_var(name, value) },
                None => unsafe { std::env::remove_var(name) },
            }
        }
        Self(previous)
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (name, value) in self.0.drain(..) {
            match value {
                Some(value) => unsafe { std::env::set_var(name, value) },
                None => unsafe { std::env::remove_var(name) },
            }
        }
    }
}

struct Fixture {
    tmp: tempfile::TempDir,
    mock: MockSaas,
    log: PathBuf,
    state: AppState,
    _env: EnvGuard,
}

impl Fixture {
    fn note(&self, text: &str) {
        use std::io::Write as _;
        if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(&self.log)
        {
            let _ = writeln!(file, "{text}");
        }
    }

    /// The session's workspace, which the proposal artifacts are written in.
    fn workspace(&self) -> PathBuf {
        self.tmp.path().join("workspace")
    }

    /// The requests the mock received for `method target`.
    fn requests(&self, method: &str, target: &str) -> Vec<Recorded> {
        self.mock
            .requests()
            .into_iter()
            .filter(|request| request.method == method && request.target == target)
            .collect()
    }
}

/// The `ah` under test, with the production `ah-mcp-connector` beside it: the
/// setup script builds it into the same target directory, and a built-in
/// connector's server is found only beside `ah` (decision S).
fn ah_with_the_connector_beside_it() -> PathBuf {
    let ah = PathBuf::from(env!("CARGO_BIN_EXE_ah"));
    let connector = ah_test_paths::require_workspace_binary("ah-mcp-connector");
    let beside = ah.with_file_name("ah-mcp-connector");
    assert_eq!(
        std::fs::canonicalize(&connector).ok(),
        std::fs::canonicalize(&beside).ok(),
        "the setup script's ah-mcp-connector ({}) must be the one beside the ah under test ({})",
        connector.display(),
        beside.display()
    );
    ah
}

/// The fixture: a home under the home filesystem (which the sandbox shows;
/// its `/tmp` is private) whose vault holds `sealed`, the mock SaaS API
/// answering for `hosts` as `responder` says, and a server that knows the
/// session. The connector is the built-in one: nothing is installed.
async fn fixture(name: &str, sealed: &[Sealed], hosts: &[&str], responder: Responder) -> Fixture {
    let ah = ah_with_the_connector_beside_it();
    let base = std::env::var_os("AH_TEST_TMPDIR_BASE")
        .or_else(|| std::env::var_os("HOME"))
        .expect("a home filesystem for sandbox fixtures");
    let tmp = tempfile::Builder::new().prefix(".m45-").tempdir_in(base).expect("fixture dir");
    let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/ah-report/connector-builtin-approved-call");
    std::fs::create_dir_all(&log_dir).expect("log dir");
    let log = log_dir.join(format!("{name}-{}.log", uuid::Uuid::new_v4()));

    let home = tmp.path().join("h");
    let workspace = tmp.path().join("workspace");
    for dir in [&home, &workspace] {
        std::fs::create_dir_all(dir).expect("fixture dirs");
    }
    std::fs::write(home.join("config.toml"), "").expect("an empty config");

    let root = generate_ca("M4/M5 approved-execution test root").expect("test root");
    let mock = MockSaas::start_with(&root, hosts, responder).await;
    let roots = tmp.path().join("upstream-roots.pem");
    std::fs::write(&roots, &root.cert_pem).expect("write the test root");
    let routes = hosts
        .iter()
        .map(|host| format!("{host}={}", mock.addr))
        .collect::<Vec<_>>()
        .join(",");

    let proposals_dir = home.join("connector-proposals");
    let env = EnvGuard::set(vec![
        ("AH_HOME", Some(home.clone().into())),
        ("AH_BIN", Some(ah.into())),
        ("AH_VAULT_PASSPHRASE", Some(PASSPHRASE.into())),
        (
            "AH_CONNECTOR_BROKER_TEST_UPSTREAM_ROOTS_PEM_FILE",
            Some(roots.clone().into()),
        ),
        (
            "AH_CONNECTOR_BROKER_TEST_UPSTREAM_ROUTES",
            Some(routes.into()),
        ),
        ("AH_DAEMON_DB_PATH", Some(home.join("daemon.sqlite").into())),
        ("AH_LAUNCH_SECRETS_FD", None),
        ("AH_LAUNCH_SECRETS_SOCKET", None),
        ("AH_DAEMON_SOCKET", None),
        ("AH_DAEMON_URL", None),
        ("AH_SESSION_ID", None),
        ("AH_THIRD_PARTY_GRANT", None),
        // The executor alone sets it, from its plan; the test process must
        // not hand one down.
        (ah_extensions::approved_call::APPROVED_CALL_ENV, None),
    ]);

    // The executor credentials, sealed in the vault the server's `ah` opens.
    let credentials = home.join("credentials");
    Vault::open(&credentials).create(PASSPHRASE).expect("create the vault");
    let config = CredentialsConfig {
        storage_path: Some(credentials),
        ..CredentialsConfig::default()
    };
    for credential in sealed {
        // A service with an OAuth sign-in profile is sealed as the token
        // bundle the sign-in leaves; one without (WordPress.com, Webflow, X,
        // LinkedIn) is sealed as `ah credentials add --kind
        // oauth_subscription` seals a token the operator supplies: the token
        // itself.
        let input = match credential.kind {
            ServiceCredentialKind::OauthSubscription
                if profile_for(credential.service).is_some() =>
            {
                ServiceCredentialInput::new(
                    credential.name.into(),
                    credential.service.into(),
                    ServiceCredentialKind::OauthSubscription,
                    json!({
                        "schema": "ah.service_credential.oauth.v1",
                        "access_token": credential.secret,
                        "refresh_token": format!("refresh-{}", credential.name),
                        "expires_at": now_unix() + 3600,
                        "allowed_egress_hosts": [credential.host],
                        // The broker binds a sign-in only with its provider's
                        // token endpoint.
                        "token_url": profile_for(credential.service)
                            .map(|profile| profile.token_url.to_string())
                            .unwrap_or_default(),
                        "client_id": "m45-client-id",
                        "client_secret": null,
                        "client_auth": "body",
                        "scopes": [],
                    })
                    .to_string(),
                )
            }
            kind => {
                let mut input = ServiceCredentialInput::new(
                    credential.name.into(),
                    credential.service.into(),
                    kind,
                    credential.secret.into(),
                );
                input.allowed_egress_hosts = vec![credential.host.into()];
                input
            }
        };
        add_service_credential(&config, input, Some(PASSPHRASE.into()), true, "added")
            .unwrap_or_else(|error| panic!("seal {}: {error:#}", credential.name));
    }

    let config = ServerConfig {
        database_path: ":memory:".to_string(),
        connector_proposals_dir: Some(proposals_dir),
        ..Default::default()
    };
    let state = DefaultServerDependencies::new_read_only(config)
        .await
        .expect("server")
        .into_state();
    let mut record = ah_local_db::SessionRecord::new(SESSION, "running", "2026-11-20T00:00:00Z");
    record.workspace_path = Some(workspace.to_string_lossy().into_owned());
    record.runtime_config = Some(json!({ "sandbox": { "mode": "dynamic" } }).to_string());
    ah_local_db::SessionStore::for_database(&state.db, &ah_local_db::TenantContext::default())
        .insert(&record)
        .await
        .expect("session row");

    let fx = Fixture {
        tmp,
        mock,
        log,
        state,
        _env: env,
    };
    fx.note(&format!("{name}: fixture ready"));
    fx
}

/// Hold `tool` of the built-in `extension` with `arguments`, as the gateway
/// does, and approve it as the owner.
async fn hold_and_approve(fx: &Fixture, extension: &str, tool: &str, arguments: Value) -> Proposal {
    let (_, Json(response)) = create_proposal(
        Extension(ah_local_db::TenantContext::default()),
        State(fx.state.clone()),
        Json(CreateProposalRequest {
            extension: extension.to_string(),
            tool: tool.to_string(),
            arguments,
            session_id: SESSION.to_string(),
            supporting_documents: vec![],
        }),
    )
    .await
    .expect("held");
    let held = response.proposal;
    let dir = fx.state.config.connector_proposals_dir.clone().expect("a proposal dir");
    let token = read_approver_token(&dir).expect("readable").expect("the approver token");
    let mut headers = HeaderMap::new();
    headers.insert(APPROVER_HEADER, token.parse().unwrap());
    let Json(done) = approve_proposal(
        Extension(ah_local_db::TenantContext::default()),
        Extension(RequestPrincipal(None)),
        State(fx.state.clone()),
        headers,
        AxumPath(held.id.clone()),
        Some(Json(DecideProposalRequest { note: None })),
    )
    .await
    .expect("approved");
    fx.note(&format!(
        "approved: {done:#?}\nmock requests: {:#?}",
        fx.mock.requests()
    ));
    done
}

/// The write reached the provider once, with the executor's credential in
/// bearer form, and no other secret.
fn assert_one_write_with(fx: &Fixture, write: &[Recorded], secret: &str) {
    let log = fx.log.display();
    assert_eq!(write.len(), 1, "one write: {write:#?}; log: {log}");
    assert_eq!(
        write[0].authorization.as_deref(),
        Some(format!("Bearer {secret}").as_str()),
        "the executor's write credential, through the broker; log: {log}"
    );
}

/// M4: approving a held `stripe.refunds.create` of the built-in
/// `stripe-finance` executes it once through `create_refund`: the charge's
/// currency is read, then the refund is posted with the proposal id as
/// Stripe's `Idempotency-Key`, both with the executor's write key.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn approving_a_held_stripe_refund_runs_the_write_function_once() {
    let responder: Responder = Arc::new(|method: &str, target: &str| match (method, target) {
        ("GET", "/v1/charges/ch_m45") => (
            200,
            json!({"id": "ch_m45", "object": "charge", "currency": "usd", "amount": 10000})
                .to_string(),
        ),
        ("POST", "/v1/refunds") => (
            200,
            json!({"id": "re_m45", "object": "refund", "status": "succeeded", "currency": "usd",
                   "amount": 4200, "charge": "ch_m45"})
            .to_string(),
        ),
        _ => (
            404,
            json!({"error": {"type": "invalid_request_error"}}).to_string(),
        ),
    });
    let fx = fixture(
        "approving_a_held_stripe_refund_runs_the_write_function_once",
        &[Sealed {
            name: "stripe-write-key",
            service: "stripe",
            kind: ServiceCredentialKind::ApiKey,
            secret: STRIPE_WRITE_KEY,
            host: "api.stripe.com",
        }],
        &["api.stripe.com"],
        responder,
    )
    .await;
    let log = fx.log.display().to_string();
    let done = hold_and_approve(
        &fx,
        "stripe-finance",
        "stripe.refunds.create",
        json!({"charge": "ch_m45", "amount_usd": 42, "reason": "requested_by_customer"}),
    )
    .await;
    assert_eq!(done.execution.state, "executed", "{done:#?}; log: {log}");

    let check = fx.requests("GET", "/v1/charges/ch_m45");
    assert_one_write_with(&fx, &check, STRIPE_WRITE_KEY);
    let refund = fx.requests("POST", "/v1/refunds");
    assert_one_write_with(&fx, &refund, STRIPE_WRITE_KEY);
    assert_eq!(
        refund[0].header("idempotency-key").as_deref(),
        Some(done.id.as_str()),
        "the proposal id is Stripe's idempotency key; log: {log}"
    );
    assert_eq!(
        String::from_utf8_lossy(&refund[0].body),
        "charge=ch_m45&amount=4200&reason=requested_by_customer",
        "exactly the approved refund; log: {log}"
    );
    assert_eq!(
        fx.mock.requests().len(),
        2,
        "nothing else was sent; log: {log}"
    );
}

/// The QuickBooks company of the tests.
const REALM: &str = "9130357766900456";

/// M4: approving a held `quickbooks.journal_entries.create` of the built-in
/// `quickbooks-accounting` executes it once through `create_journal_entry`
/// with the executor's `qbo-write-oauth` sign-in, the proposal id as
/// Intuit's `requestid`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn approving_a_held_quickbooks_journal_entry_runs_the_write_function_once() {
    let entry_path = format!("/v3/company/{REALM}/journalentry");
    let responder: Responder = {
        let entry_path = entry_path.clone();
        Arc::new(move |method: &str, target: &str| {
            let path = target.split('?').next().unwrap_or_default();
            if method == "POST" && path == entry_path {
                (
                    200,
                    json!({"JournalEntry": {"Id": "227", "SyncToken": "0", "TxnDate": "2026-10-31",
                           "TotalAmt": 150.25, "CurrencyRef": {"value": "USD"}, "Line": []},
                           "time": "2026-11-01T09:00:00.000-07:00"})
                    .to_string(),
                )
            } else {
                (
                    404,
                    json!({"Fault": {"type": "ValidationFault"}}).to_string(),
                )
            }
        })
    };
    let fx = fixture(
        "approving_a_held_quickbooks_journal_entry_runs_the_write_function_once",
        &[Sealed {
            name: "qbo-write-oauth",
            service: "quickbooks",
            kind: ServiceCredentialKind::OauthSubscription,
            secret: QUICKBOOKS_WRITE_TOKEN,
            host: "quickbooks.api.intuit.com",
        }],
        &["quickbooks.api.intuit.com"],
        responder,
    )
    .await;
    let log = fx.log.display().to_string();
    let done = hold_and_approve(
        &fx,
        "quickbooks-accounting",
        "quickbooks.journal_entries.create",
        json!({
            "realm_id": REALM, "txn_date": "2026-10-31", "private_note": "Accrue October consulting",
            "total_usd": 150.25,
            "lines": [
                {"posting_type": "Debit", "account_id": "39", "amount_usd": "150.25"},
                {"posting_type": "Credit", "account_id": "44", "amount_usd": 150.25}
            ]
        }),
    )
    .await;
    assert_eq!(done.execution.state, "executed", "{done:#?}; log: {log}");
    let target = format!("{entry_path}?minorversion=75&requestid={}", done.id);
    let post = fx.requests("POST", &target);
    assert_one_write_with(&fx, &post, QUICKBOOKS_WRITE_TOKEN);
    assert_eq!(
        fx.mock.requests().len(),
        1,
        "nothing else was sent, and the proposal id is the requestid: {:#?}; log: {log}",
        fx.mock.requests()
    );
}

/// M4, operator option 4: approving a held `quickbooks.accounts.list` of the
/// built-in `quickbooks-accounting` (a read: the session holds no QuickBooks
/// credential, so every QuickBooks call is an approved call) runs it once
/// through the real executor and the production `ah-mcp-connector`: Intuit
/// receives one `GET` of the query endpoint with the executor's
/// `qbo-write-oauth` sign-in and nothing else, the proposal is executed, and
/// the normalised records reach the session through the receipt: whole in
/// the REST `Proposal` (`execution.receipt.response`, what `ah proposals
/// show --json` prints) and in the `## Execution receipt` of the artifact in
/// the session's workspace. No token is in either.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn approving_a_held_quickbooks_read_runs_it_once_and_returns_the_records() {
    let query_path = format!("/v3/company/{REALM}/query");
    let responder: Responder = {
        let query_path = query_path.clone();
        Arc::new(move |method: &str, target: &str| {
            let path = target.split('?').next().unwrap_or_default();
            if method == "GET" && path == query_path {
                (
                    200,
                    json!({"QueryResponse": {"Account": [
                        {"Id": "35", "SyncToken": "0", "Name": "Checking", "FullyQualifiedName": "Checking",
                         "AcctNum": "1010", "Active": true, "Classification": "Asset", "AccountType": "Bank",
                         "AccountSubType": "Checking", "CurrentBalance": 1201.0,
                         "CurrencyRef": {"value": "USD", "name": "United States Dollar"}}
                    ], "startPosition": 1, "maxResults": 1}, "time": "2026-11-21T09:00:00.000-07:00"})
                    .to_string(),
                )
            } else {
                (
                    404,
                    json!({"Fault": {"type": "ValidationFault"}}).to_string(),
                )
            }
        })
    };
    let fx = fixture(
        "approving_a_held_quickbooks_read_runs_it_once_and_returns_the_records",
        &[Sealed {
            name: "qbo-write-oauth",
            service: "quickbooks",
            kind: ServiceCredentialKind::OauthSubscription,
            secret: QUICKBOOKS_WRITE_TOKEN,
            host: "quickbooks.api.intuit.com",
        }],
        &["quickbooks.api.intuit.com"],
        responder,
    )
    .await;
    let log = fx.log.display().to_string();
    let done = hold_and_approve(
        &fx,
        "quickbooks-accounting",
        "quickbooks.accounts.list",
        json!({"realm_id": REALM, "max_results": 1}),
    )
    .await;
    assert_eq!(done.execution.state, "executed", "{done:#?}; log: {log}");

    let target = format!(
        "{query_path}?query=select%20%2A%20from%20Account%20STARTPOSITION%201%20MAXRESULTS%201&minorversion=75"
    );
    let read = fx.requests("GET", &target);
    assert_one_write_with(&fx, &read, QUICKBOOKS_WRITE_TOKEN);
    assert_eq!(
        fx.mock.requests().len(),
        1,
        "one read and nothing else: {:#?}; log: {log}",
        fx.mock.requests()
    );

    // The REST `Proposal` (`ah proposals show --json`) carries the whole
    // answer.
    let Json(shown) = get_proposal(
        Extension(ah_local_db::TenantContext::default()),
        State(fx.state.clone()),
        AxumPath(done.id.clone()),
    )
    .await
    .expect("the proposal");
    let receipt = shown.execution.receipt.as_ref().expect("an executed proposal's receipt");
    assert_eq!(receipt.outcome, "effect_performed", "log: {log}");
    let records = &receipt.response["result"]["structuredContent"]["records"];
    assert_eq!(
        records,
        &json!([{"source": "quickbooks", "kind": "account", "source_id": "35", "name": "Checking",
                 "fully_qualified_name": "Checking", "number": "1010", "classification": "Asset",
                 "type": "Bank", "subtype": "Checking", "currency": "USD", "balance": "1201",
                 "active": true}]),
        "the normalised records are in the receipt; log: {log}"
    );

    // The artifact in the session's workspace carries them too.
    let artifact = std::fs::read_to_string(fx.workspace().join(&shown.artifact_path))
        .expect("the proposal artifact in the session's workspace");
    assert!(
        shown.artifact_path.starts_with("departments/finance/inbox/quickbooks/reads/"),
        "{}",
        shown.artifact_path
    );
    let receipt_section = artifact
        .split("## Execution receipt")
        .nth(1)
        .unwrap_or_else(|| panic!("an execution receipt in the artifact: {artifact}"));
    assert!(
        receipt_section.contains("\"source_id\": \"35\"")
            && receipt_section.contains("\"balance\": \"1201\""),
        "{receipt_section}"
    );

    let shown_text = serde_json::to_string(&shown).unwrap();
    for text in [&shown_text, &artifact] {
        assert!(
            !leaks(text.as_bytes(), QUICKBOOKS_WRITE_TOKEN),
            "the executor's token is in what the session can read; log: {log}"
        );
    }
}

/// M4: approving a held `xero.bills.create_draft` of the built-in
/// `xero-accounting` executes it once through `create_draft_bill` with the
/// executor's `xero-write-oauth` sign-in, the proposal id as Xero's
/// `Idempotency-Key`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn approving_a_held_xero_draft_bill_runs_the_write_function_once() {
    let tenant = "70784a63-d24b-46a9-a4db-0e70a274b056";
    let responder: Responder = Arc::new(|method: &str, target: &str| {
        match (method, target) {
        ("PUT", "/api.xro/2.0/Invoices") => (
            200,
            json!({"Id": "2c9d4a3e-0000-4000-8000-000000000010", "Status": "OK",
                   "Invoices": [{"Type": "ACCPAY", "InvoiceID": "0032f627-6b8a-4e8a-8b5c-2ab4e6f0a7c2",
                                 "Status": "DRAFT", "CurrencyCode": "USD", "LineAmountTypes": "Inclusive",
                                 "Total": 1250.0,
                                 "Contact": {"ContactID": "c6c7b870-bb4d-489a-921e-2f0ee4192ff9"}}]})
            .to_string(),
        ),
        _ => (404, json!({"Message": "not found"}).to_string()),
    }
    });
    let fx = fixture(
        "approving_a_held_xero_draft_bill_runs_the_write_function_once",
        &[Sealed {
            name: "xero-write-oauth",
            service: "xero",
            kind: ServiceCredentialKind::OauthSubscription,
            secret: XERO_WRITE_TOKEN,
            host: "api.xero.com",
        }],
        &["api.xero.com"],
        responder,
    )
    .await;
    let log = fx.log.display().to_string();
    let done = hold_and_approve(
        &fx,
        "xero-accounting",
        "xero.bills.create_draft",
        json!({
            "tenant_id": tenant, "contact_id": "c6c7b870-bb4d-489a-921e-2f0ee4192ff9",
            "date": "2026-10-15", "due_date": "2026-10-29", "reference": "RPT445-1", "total_usd": 1250,
            "line_items": [
                {"description": "October retainer", "amount_usd": 1000, "account_code": "400"},
                {"description": "Media buy", "amount_usd": "250.00", "account_code": "400"}
            ]
        }),
    )
    .await;
    assert_eq!(done.execution.state, "executed", "{done:#?}; log: {log}");
    let put = fx.requests("PUT", "/api.xro/2.0/Invoices");
    assert_one_write_with(&fx, &put, XERO_WRITE_TOKEN);
    assert_eq!(
        put[0].header("idempotency-key").as_deref(),
        Some(done.id.as_str()),
        "the proposal id is Xero's idempotency key; log: {log}"
    );
    assert_eq!(
        put[0].header("xero-tenant-id").as_deref(),
        Some(tenant),
        "log: {log}"
    );
    assert_eq!(
        fx.mock.requests().len(),
        1,
        "nothing else was sent; log: {log}"
    );
}

/// M5: approving a held `hubspot.deals.update_stage` of the built-in
/// `hubspot-crm` executes it once through `update_deal_stage` with the
/// executor's write token. HubSpot takes no idempotency key, so none is sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn approving_a_held_hubspot_stage_change_runs_the_write_function_once() {
    let responder: Responder = Arc::new(|method: &str, target: &str| match (method, target) {
        ("PATCH", "/crm/v3/objects/deals/4451") => (
            200,
            json!({"id": "4451", "properties": {"dealstage": "closedwon", "dealname": "Renewal"}})
                .to_string(),
        ),
        _ => (404, json!({"status": "error"}).to_string()),
    });
    let fx = fixture(
        "approving_a_held_hubspot_stage_change_runs_the_write_function_once",
        &[Sealed {
            name: "hubspot-write-oauth",
            service: "hubspot",
            kind: ServiceCredentialKind::OauthSubscription,
            secret: HUBSPOT_WRITE_TOKEN,
            host: "api.hubapi.com",
        }],
        &["api.hubapi.com"],
        responder,
    )
    .await;
    let log = fx.log.display().to_string();
    let done = hold_and_approve(
        &fx,
        "hubspot-crm",
        "hubspot.deals.update_stage",
        json!({"deal_id": "4451", "stage_id": "closedwon"}),
    )
    .await;
    assert_eq!(done.execution.state, "executed", "{done:#?}; log: {log}");
    let patch = fx.requests("PATCH", "/crm/v3/objects/deals/4451");
    assert_one_write_with(&fx, &patch, HUBSPOT_WRITE_TOKEN);
    let body: Value = serde_json::from_slice(&patch[0].body).unwrap_or(Value::Null);
    assert_eq!(
        body,
        json!({"properties": {"dealstage": "closedwon"}}),
        "log: {log}"
    );
    assert_eq!(
        fx.mock.requests().len(),
        1,
        "nothing else was sent; log: {log}"
    );
}

/// M5: approving a held `webflow.items.publish` of the built-in
/// `cms-social-publisher` executes it once through `webflow_publish` with the
/// executor's Webflow token; the connector's other executor credentials are
/// bound too (a call needs every one it declares) and reach no provider.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn approving_a_held_webflow_publication_runs_the_write_function_once() {
    let responder: Responder = Arc::new(|method: &str, target: &str| match (method, target) {
        ("POST", "/v2/collections/6501f2b8a8d6c1e5d0a1b2c3/items/publish") => (
            202,
            json!({"publishedItemIds": ["6501f3c0b9e7d2f6e1b2c3d6"]}).to_string(),
        ),
        _ => (404, json!({"message": "not found"}).to_string()),
    });
    let fx = fixture(
        "approving_a_held_webflow_publication_runs_the_write_function_once",
        &[
            Sealed {
                name: "wordpress-com-write-oauth",
                service: "wordpress-com",
                kind: ServiceCredentialKind::OauthSubscription,
                secret: "wpcom-M45-unused",
                host: "public-api.wordpress.com",
            },
            Sealed {
                name: "webflow-write-token",
                service: "webflow",
                kind: ServiceCredentialKind::BearerToken,
                secret: WEBFLOW_WRITE_TOKEN,
                host: "api.webflow.com",
            },
            Sealed {
                name: "x-write-oauth",
                service: "x",
                kind: ServiceCredentialKind::OauthSubscription,
                secret: "x-M45-unused",
                host: "api.x.com",
            },
            Sealed {
                name: "linkedin-write-oauth",
                service: "linkedin",
                kind: ServiceCredentialKind::OauthSubscription,
                secret: "linkedin-M45-unused",
                host: "api.linkedin.com",
            },
        ],
        &["api.webflow.com"],
        responder,
    )
    .await;
    let log = fx.log.display().to_string();
    let done = hold_and_approve(
        &fx,
        "cms-social-publisher",
        "webflow.items.publish",
        json!({"collection_id": "6501f2b8a8d6c1e5d0a1b2c3", "item_ids": ["6501f3c0b9e7d2f6e1b2c3d6"]}),
    )
    .await;
    assert_eq!(done.execution.state, "executed", "{done:#?}; log: {log}");
    let publish = fx.requests(
        "POST",
        "/v2/collections/6501f2b8a8d6c1e5d0a1b2c3/items/publish",
    );
    assert_one_write_with(&fx, &publish, WEBFLOW_WRITE_TOKEN);
    let body: Value = serde_json::from_slice(&publish[0].body).unwrap_or(Value::Null);
    assert_eq!(
        body,
        json!({"itemIds": ["6501f3c0b9e7d2f6e1b2c3d6"]}),
        "log: {log}"
    );
    for request in fx.mock.requests() {
        for unused in ["wpcom-M45-unused", "x-M45-unused", "linkedin-M45-unused"] {
            assert!(
                !leaks(&request.raw, unused),
                "{unused} reached Webflow; log: {log}"
            );
        }
    }
    assert_eq!(
        fx.mock.requests().len(),
        1,
        "nothing else was sent; log: {log}"
    );
}

/// The four executor credentials `cms-social-publisher` declares, every one of
/// which a call of it binds: WordPress.com's with `wordpress`, the others with
/// tokens no request may carry.
fn cms_social_executor_credentials(wordpress: &'static str) -> [Sealed; 4] {
    [
        Sealed {
            name: "wordpress-com-write-oauth",
            service: "wordpress-com",
            kind: ServiceCredentialKind::OauthSubscription,
            secret: wordpress,
            host: "public-api.wordpress.com",
        },
        Sealed {
            name: "webflow-write-token",
            service: "webflow",
            kind: ServiceCredentialKind::BearerToken,
            secret: "wf-M45-unused",
            host: "api.webflow.com",
        },
        Sealed {
            name: "x-write-oauth",
            service: "x",
            kind: ServiceCredentialKind::OauthSubscription,
            secret: "x-M45-unused",
            host: "api.x.com",
        },
        Sealed {
            name: "linkedin-write-oauth",
            service: "linkedin",
            kind: ServiceCredentialKind::OauthSubscription,
            secret: "linkedin-M45-unused",
            host: "api.linkedin.com",
        },
    ]
}

/// M5, operator option 2 (2026-11-23): approving a held
/// `wordpress.posts.list` of the built-in `cms-social-publisher` for the
/// scheduled queue (`status: future`; a read: the session holds no
/// WordPress.com credential, so every WordPress.com call is an approved
/// call) runs it once through the real executor and the production
/// `ah-mcp-connector`: WordPress.com receives one `GET` of the site's posts
/// with the executor's `wordpress-com-write-oauth` sign-in and nothing else
/// (no other provider is called, no other executor token is sent), the
/// proposal is executed, and the normalised posts reach the session through
/// the receipt: whole in the REST `Proposal` (`execution.receipt.response`,
/// what `ah proposals show --json` prints) and in the `## Execution receipt`
/// of the artifact under `departments/marketing/inbox/wordpress/reads/` in
/// the session's workspace. No token is in either.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn approving_a_held_wordpress_queue_read_runs_it_once_and_returns_the_posts() {
    const POSTS: &str = "/wp/v2/sites/example.wordpress.com/posts";
    let responder: Responder = Arc::new(|method: &str, target: &str| {
        let path = target.split('?').next().unwrap_or_default();
        if method == "GET" && path == POSTS {
            (
                200,
                json!([{"id": 4127, "date_gmt": "2026-11-27T14:00:00", "modified_gmt": "2026-11-20T10:02:11",
                        "slug": "q4-launch-recap", "status": "future", "type": "post",
                        "link": "https://example.wordpress.com/?p=4127",
                        "title": {"rendered": "Q4 launch recap"}}])
                .to_string(),
            )
        } else {
            (
                404,
                json!({"code": "rest_no_route", "message": "No route was found"}).to_string(),
            )
        }
    });
    let fx = fixture(
        "approving_a_held_wordpress_queue_read_runs_it_once_and_returns_the_posts",
        &cms_social_executor_credentials(WORDPRESS_WRITE_TOKEN),
        &["public-api.wordpress.com"],
        responder,
    )
    .await;
    let log = fx.log.display().to_string();
    let done = hold_and_approve(
        &fx,
        "cms-social-publisher",
        "wordpress.posts.list",
        json!({"site": "example.wordpress.com", "status": "future", "per_page": 1}),
    )
    .await;
    assert_eq!(done.execution.state, "executed", "{done:#?}; log: {log}");

    let read = fx.requests("GET", &format!("{POSTS}?per_page=1&page=1&status=future"));
    assert_one_write_with(&fx, &read, WORDPRESS_WRITE_TOKEN);
    assert_eq!(
        fx.mock.requests().len(),
        1,
        "one read and nothing else: {:#?}; log: {log}",
        fx.mock.requests()
    );
    for request in fx.mock.requests() {
        for unused in ["wf-M45-unused", "x-M45-unused", "linkedin-M45-unused"] {
            assert!(
                !leaks(&request.raw, unused),
                "{unused} reached WordPress.com; log: {log}"
            );
        }
    }

    // The REST `Proposal` (`ah proposals show --json`) carries the whole
    // answer.
    let Json(shown) = get_proposal(
        Extension(ah_local_db::TenantContext::default()),
        State(fx.state.clone()),
        AxumPath(done.id.clone()),
    )
    .await
    .expect("the proposal");
    assert_eq!(shown.approval_category, "publication.approve");
    let receipt = shown.execution.receipt.as_ref().expect("an executed proposal's receipt");
    assert_eq!(receipt.outcome, "effect_performed", "log: {log}");
    let records = &receipt.response["result"]["structuredContent"]["records"];
    assert_eq!(
        records,
        &json!([{"source": "wordpress_com", "kind": "post", "source_id": 4127, "site": "example.wordpress.com",
                 "status": "future", "title": "Q4 launch recap", "slug": "q4-launch-recap",
                 "link": "https://example.wordpress.com/?p=4127",
                 "published_at": "2026-11-27T14:00:00Z", "modified_at": "2026-11-20T10:02:11Z"}]),
        "the normalised posts are in the receipt; log: {log}"
    );

    // The artifact in the session's workspace carries them too.
    assert!(
        shown.artifact_path.starts_with("departments/marketing/inbox/wordpress/reads/"),
        "{}",
        shown.artifact_path
    );
    let artifact = std::fs::read_to_string(fx.workspace().join(&shown.artifact_path))
        .expect("the proposal artifact in the session's workspace");
    let receipt_section = artifact
        .split("## Execution receipt")
        .nth(1)
        .unwrap_or_else(|| panic!("an execution receipt in the artifact: {artifact}"));
    assert!(
        receipt_section.contains("\"source_id\": 4127")
            && receipt_section.contains("\"status\": \"future\""),
        "{receipt_section}"
    );

    let shown_text = serde_json::to_string(&shown).unwrap();
    for text in [&shown_text, &artifact] {
        assert!(
            !leaks(text.as_bytes(), WORDPRESS_WRITE_TOKEN),
            "the executor's token is in what the session can read; log: {log}"
        );
    }
}

/// M6: approving a held legal or knowledge write of a built-in connector runs
/// it once through the real executor and the production `ah-mcp-connector`,
/// with that connector's executor credential and never the session's
/// (`specs/Department-SaaS-Connectors.md` § Legal and knowledge connector
/// handlers, "Write tools", "Credentials").
///
/// M6 S1 covers `notion.databases.create_row` of `notion-knowledge`: the
/// vault holds both Notion credentials, the session's read-only
/// `notion-integration-token` and the executor's `notion-write-token`, which
/// the manifest injects into the same `NOTION_ACCESS_TOKEN`. Notion receives
/// one `POST /v1/pages` with the database parent, `Notion-Version:
/// 2022-06-28` and the executor's token, and the session's token reaches no
/// request. Notion takes no idempotency key, so none is sent; the receipt
/// carries the proposal id with `provider_deduplicates: false`.
///
/// M6 S2 adds `pandadoc.documents.send` of `docusign-pandadoc-legal`, held
/// under `contracts.send` (bundle `legal.approve`): the vault holds the
/// session's read-only `pandadoc-oauth` and the executor's
/// `pandadoc-write-oauth`, which the manifest injects into the same
/// `PANDADOC_ACCESS_TOKEN`. PandaDoc receives one `POST
/// /public/v1/documents/{id}/send` with the executor's token, the subject and
/// message and never `silent`; the session's token reaches no request; and
/// the recipients' signing links (`shared_link`) PandaDoc answers with reach
/// neither the receipt nor the proposal artifact in the workspace.
///
/// M6 S3a adds the DocuSign writes to the same connector without a DocuSign
/// executor credential (`docusign-write-oauth` waits on M6 S3b), and this
/// test guards that: the vault holds only PandaDoc's credentials for the
/// connector, as an operator who uses only PandaDoc has it, and the PandaDoc
/// send above runs (the executor binds every executor credential the
/// connector declares, so a declared `docusign-write-oauth` the vault lacks
/// would fail it). Then `docusign.envelopes.send`, held under
/// `contracts.send`, is approved: the executor binds `pandadoc-write-oauth`
/// only, the production `ah-mcp-connector` has no DocuSign client until the
/// per-tenant host template exists, and the call ends `execution_failed`
/// with that server's tool error stating that nothing was sent; nothing
/// reaches DocuSign's host (the mock answers for it, and records nothing).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn approving_a_held_legal_write_runs_it_once_with_the_executor_credential() {
    const DATABASE: &str = "0f1e2d3c-4b5a-4968-8776-5a4b3c2d1e0f";
    const ROW: &str = "3c4d5e6f-7a8b-4c9d-8e0f-1a2b3c4d5e6f";
    const DOCUMENT: &str = "msFYActMfJHqNTKH8YSvF1";
    const SIGNING_LINK: &str = "https://app.pandadoc.com/document/v2?token=a1b2c3d4e5f6M6signing";
    let responder: Responder = Arc::new(|method: &str, target: &str| match (method, target) {
        ("POST", "/public/v1/documents/msFYActMfJHqNTKH8YSvF1/send") => (
            200,
            json!({"id": DOCUMENT, "name": "Acme MSA", "status": "document.sent",
                   "date_created": "2026-11-10T10:00:00.000000Z",
                   "date_modified": "2026-11-29T11:00:00.000000Z",
                   "expiration_date": null, "version": "2", "uuid": DOCUMENT,
                   "recipients": [{"id": "JQVqawXtDdsDzaaSxWQvff", "first_name": "Jordan",
                                   "last_name": "Blake", "email": "jordan@acme.example",
                                   "recipient_type": "signer", "signing_order": 1,
                                   "shared_link": SIGNING_LINK, "type": "recipient"}]})
            .to_string(),
        ),
        ("POST", "/v1/pages") => (
            200,
            json!({"object": "page", "id": ROW, "url": "https://www.notion.so/Initech-3c4d5e6f",
                   "last_edited_time": "2026-11-29T10:20:00.000Z",
                   "parent": {"type": "database_id", "database_id": DATABASE},
                   "properties": {"Name": {"id": "title", "type": "title",
                                           "title": [{"plain_text": "Initech"}]}}})
            .to_string(),
        ),
        _ => (
            404,
            json!({"object": "error", "status": 404, "code": "object_not_found"}).to_string(),
        ),
    });
    let fx = fixture(
        "approving_a_held_legal_write_runs_it_once_with_the_executor_credential",
        &[
            Sealed {
                name: "notion-write-token",
                service: "notion",
                kind: ServiceCredentialKind::BearerToken,
                secret: NOTION_WRITE_TOKEN,
                host: "api.notion.com",
            },
            Sealed {
                name: "notion-integration-token",
                service: "notion",
                kind: ServiceCredentialKind::BearerToken,
                secret: NOTION_SESSION_TOKEN,
                host: "api.notion.com",
            },
            Sealed {
                name: "pandadoc-write-oauth",
                service: "pandadoc",
                kind: ServiceCredentialKind::BearerToken,
                secret: PANDADOC_WRITE_TOKEN,
                host: "api.pandadoc.com",
            },
            Sealed {
                name: "pandadoc-oauth",
                service: "pandadoc",
                kind: ServiceCredentialKind::BearerToken,
                secret: PANDADOC_SESSION_TOKEN,
                host: "api.pandadoc.com",
            },
        ],
        &["api.notion.com", "api.pandadoc.com", "account.docusign.com"],
        responder,
    )
    .await;
    let log = fx.log.display().to_string();
    let properties = json!({"Name": {"title": [{"text": {"content": "Initech"}}]},
                            "Status": {"status": {"name": "Onboarding"}}});
    let done = hold_and_approve(
        &fx,
        "notion-knowledge",
        "notion.databases.create_row",
        json!({"database_id": DATABASE, "properties": properties}),
    )
    .await;
    assert_eq!(done.execution.state, "executed", "{done:#?}; log: {log}");
    assert_eq!(done.approval_category, "publication.approve");
    assert!(
        done.artifact_path.starts_with("departments/ops/outbox/notion-rows/"),
        "{}",
        done.artifact_path
    );

    let posts = fx.requests("POST", "/v1/pages");
    assert_one_write_with(&fx, &posts, NOTION_WRITE_TOKEN);
    assert_eq!(
        posts[0].header("notion-version").as_deref(),
        Some("2022-06-28"),
        "log: {log}"
    );
    let body: Value = serde_json::from_slice(&posts[0].body).unwrap_or(Value::Null);
    assert_eq!(
        body,
        json!({"parent": {"database_id": DATABASE}, "properties": properties}),
        "log: {log}"
    );
    assert_eq!(
        fx.mock.requests().len(),
        1,
        "nothing else was sent; log: {log}"
    );
    for request in fx.mock.requests() {
        assert!(
            !leaks(&request.raw, NOTION_SESSION_TOKEN),
            "the session's Notion token reached Notion; log: {log}"
        );
        assert!(
            request.header("idempotency-key").is_none(),
            "Notion takes no idempotency key; log: {log}"
        );
    }

    let receipt = done.execution.receipt.as_ref().expect("an executed proposal's receipt");
    assert_eq!(receipt.outcome, "effect_performed", "log: {log}");
    let output = &receipt.response["result"]["structuredContent"];
    assert_eq!(output["record"]["source_id"], ROW, "log: {log}");
    assert_eq!(
        output["idempotency"],
        json!({"key": done.id, "provider_deduplicates": false}),
        "log: {log}"
    );

    // M6 S2: a PandaDoc send for signature.
    let done = hold_and_approve(
        &fx,
        "docusign-pandadoc-legal",
        "pandadoc.documents.send",
        json!({"document_id": DOCUMENT, "subject": "Please sign: Acme MSA",
               "message": "The MSA is ready for your signature."}),
    )
    .await;
    assert_eq!(done.execution.state, "executed", "{done:#?}; log: {log}");
    assert_eq!(done.approval_category, "legal.approve");
    assert!(
        done.artifact_path.starts_with("departments/legal/outbox/signature-requests/"),
        "{}",
        done.artifact_path
    );
    let sends = fx.requests("POST", &format!("/public/v1/documents/{DOCUMENT}/send"));
    assert_one_write_with(&fx, &sends, PANDADOC_WRITE_TOKEN);
    let body: Value = serde_json::from_slice(&sends[0].body).unwrap_or(Value::Null);
    assert_eq!(
        body,
        json!({"subject": "Please sign: Acme MSA",
               "message": "The MSA is ready for your signature."}),
        "never `silent`; log: {log}"
    );
    assert_eq!(
        fx.mock.requests().len(),
        2,
        "nothing else was sent; log: {log}"
    );
    for request in fx.mock.requests() {
        assert!(
            !leaks(&request.raw, PANDADOC_SESSION_TOKEN),
            "the session's PandaDoc token reached a provider; log: {log}"
        );
        assert!(
            request.header("idempotency-key").is_none(),
            "PandaDoc takes no idempotency key; log: {log}"
        );
    }
    let receipt = done.execution.receipt.as_ref().expect("an executed proposal's receipt");
    assert_eq!(receipt.outcome, "effect_performed", "log: {log}");
    let output = &receipt.response["result"]["structuredContent"];
    assert_eq!(output["kind"], "contract", "log: {log}");
    assert_eq!(output["record"]["status"], "sent", "log: {log}");
    assert_eq!(
        output["record"]["recipients"],
        json!([{"signer_name": "Jordan Blake", "email": "jordan@acme.example"}]),
        "log: {log}"
    );
    let shown = serde_json::to_string(&done).unwrap();
    assert!(
        !shown.contains("shared_link") && !shown.contains("M6signing"),
        "no signing link reaches the session's proposal; log: {log}"
    );
    let artifact = std::fs::read_to_string(fx.workspace().join(&done.artifact_path))
        .expect("the proposal artifact in the workspace");
    assert!(
        artifact.contains("## Execution receipt") && artifact.contains("jordan@acme.example"),
        "the receipt is in the artifact: {artifact}"
    );
    assert!(
        !artifact.contains("shared_link") && !artifact.contains("M6signing"),
        "no signing link reaches the workspace; log: {log}"
    );

    // M6 S3a: a DocuSign send, held under `contracts.send` and approved. The
    // production server has no DocuSign client, so the approved call is its
    // tool error that nothing was sent; it is not a refusal to bind the
    // executor's credentials (the connector declares only
    // `pandadoc-write-oauth`, which the vault holds).
    let done = hold_and_approve(
        &fx,
        "docusign-pandadoc-legal",
        "docusign.envelopes.send",
        json!({"account_id": "8f1c2d3e-4a5b-4c6d-8e7f-9a0b1c2d3e4f",
               "envelope_id": "93be49ab-afa0-4adf-933c-f752070d71ec"}),
    )
    .await;
    assert_eq!(done.approval_category, "legal.approve");
    assert!(
        done.artifact_path.starts_with("departments/legal/outbox/signature-requests/"),
        "{}",
        done.artifact_path
    );
    assert_eq!(done.execution.state, "failed", "{done:#?}; log: {log}");
    let receipt = done.execution.receipt.as_ref().expect("a failed proposal's receipt");
    assert_eq!(receipt.outcome, "execution_failed", "log: {log}");
    let answer = receipt.response.to_string();
    assert!(
        answer.contains("cannot reach DocuSign yet") && answer.contains("Nothing was sent"),
        "the server ran the call and refused it for want of a DocuSign host: {answer}; log: {log}"
    );
    assert_eq!(
        fx.mock.requests().len(),
        2,
        "nothing reached DocuSign or any other provider; log: {log}"
    );
}
