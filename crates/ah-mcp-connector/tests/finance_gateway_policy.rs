// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The packaged `stripe-finance` policy enforced on the real connector
//! (milestone M4): the production Connector Tool Gateway proxy
//! (`ah_cli::extensions::gateway::run_proxy`, with the policy loaded the way
//! `ah extensions connector-gateway` loads it, from the built-in Extension)
//! in front of the built `ah-mcp-connector stripe --mode write-gated`
//! binary. A read passes through to the Stripe API, a forbidden tool is
//! refused by the gateway without reaching anything, and a refund is held as
//! a `spend.approve` proposal by a real REST server, its amount routed
//! against the spend envelope, with no request to Stripe.
//!
//! The packaged `quickbooks-accounting` policy the same way: the session
//! holds no QuickBooks credential (operator option 4, 2026-11-21), so every
//! QuickBooks tool, the reads included, is write-gated, and a read is held as
//! a `spend.approve` proposal with nothing sent to Intuit
//! (`specs/Department-SaaS-Connectors.md` § Finance connector handlers,
//! "QuickBooks: every call is an approved call").
//!
//! This drives the gateway directly rather than through `ah <agent> --with
//! stripe-finance`: a launch refuses this connector until credential
//! brokering lands (operator decision C, asserted in `ah-extensions`'
//! built-in tests).
//!
//! What is a stand-in, and why:
//!
//! - **The Stripe API is a fixture replay** inside an `InterceptingProxy`
//!   (the framework's credential-free fixture mode: `HTTPS_PROXY` and a
//!   per-test CA bundle reach `api.stripe.com` without a network or an
//!   account). Its answers are hand-authored from Stripe's API reference
//!   (`tests/fixtures/finance/stripe-reads.json`). Only a recorder at the API
//!   can show that the refund never reached it.
//! - **The REST server is the crate's `RestHarness`** over an in-memory
//!   database with a stand-in task controller, exactly as the gateway's own
//!   end-to-end tests (`crates/ah-cli/tests/connector_gateway_cli.rs`) hold
//!   proposals; the session the proposal is bound to is inserted as a launch
//!   registers one. The proposal store, routing and artifact are real.
//! - **The credential is a broker placeholder**, the value a brokered session
//!   holds (Stripe; the QuickBooks session holds none).

mod common;

use std::sync::Arc;
use std::time::Duration;

use ah_cli::extensions::gateway::{
    HoldRefusal, Interceptor, ProposalSink, hold_refusal, load_connector_policy, run_proxy,
};
use ah_cli::extensions::gateway_policy::PolicySource;
use ah_mcp_connector::test_support::{InterceptingProxy, TestCa};
use ah_rest_api_contract::{CreateProposalRequest, CreateProposalResponse};
use ah_rest_server::ServerConfig;
use ah_rest_server::config::AcpConfig;
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use common::{TestLog, finance_fixtures};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};

const SESSION: &str = "session-finance-m4";
const TOKEN: &str = "ah_broker_ref:stripe:stripe-restricted-key";

/// The gateway's `POST /api/v1/proposals` client, as `RestProposalSink` is in
/// production (that type needs a configured `ah` REST target; this is the
/// same call on a client aimed at the harness).
struct ServerSink {
    client: ah_rest_client::RestClient,
}

impl ProposalSink for ServerSink {
    async fn hold(
        &self,
        request: CreateProposalRequest,
    ) -> Result<CreateProposalResponse, HoldRefusal> {
        self.client
            .create_proposal(&request)
            .await
            .map_err(|error| hold_refusal(&error))
    }
}

/// The gateway's read of its session's effective capability policy
/// (`GET /api/v1/sessions/{id}/capability-policy`), on the same client.
impl PolicySource for ServerSink {
    async fn effective_policy(
        &self,
        session_id: &str,
    ) -> Result<ah_rest_api_contract::SessionEffectivePolicy, String> {
        self.client
            .session_capability_policy(session_id)
            .await
            .map_err(|error| error.to_string())
    }
}

/// What a gateway test runs against: an empty `$AH_HOME` (so the built-in
/// manifest is what resolves), the session's workspace, the provider's
/// fixture replay behind an intercepting proxy, and a REST server that knows
/// the session.
struct Rig {
    home: tempfile::TempDir,
    workspace: tempfile::TempDir,
    provider: InterceptingProxy,
    harness: RestHarness,
    sink: ServerSink,
}

impl Rig {
    /// Start the rig, with `env` set in this process's environment, which the
    /// connector inherits from the gateway that spawns it. nextest runs each
    /// test in its own process, so the environment is the test's own.
    async fn start(
        fixtures: ah_mcp_connector::test_support::FixtureSet,
        env: &[(&str, &str)],
    ) -> Self {
        let home = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let ca = TestCa::generate().unwrap();
        let ca_path = home.path().join("session-ca.pem");
        std::fs::write(&ca_path, ca.certificate_pem()).unwrap();
        let provider = InterceptingProxy::start(ca, fixtures).await.unwrap();
        // SAFETY: set before any thread of this test reads the environment;
        // the test process runs this test alone.
        unsafe {
            std::env::set_var("AH_HOME", home.path());
            std::env::set_var("HTTPS_PROXY", provider.proxy_url());
            std::env::set_var("SSL_CERT_FILE", &ca_path);
            for (name, value) in env {
                std::env::set_var(name, value);
            }
        }

        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            api_key: None,
            enable_cors: true,
            acp: AcpConfig {
                enabled: false,
                bind_addr: "127.0.0.1:0".parse().unwrap(),
                ..AcpConfig::default()
            },
            connector_proposals_dir: Some(home.path().join("connector-proposals")),
            ..ServerConfig::default()
        };
        let harness =
            RestHarness::start_with_config(Arc::new(TestTaskController::new()), config).await;
        let mut session =
            ah_local_db::SessionRecord::new(SESSION, "running", "2026-11-14T00:00:00Z");
        session.workspace_path = Some(workspace.path().to_string_lossy().into_owned());
        ah_local_db::SessionStore::for_database(
            &harness.db,
            &ah_local_db::TenantContext::default(),
        )
        .insert(&session)
        .await
        .expect("session row");
        let sink = ServerSink {
            client: ah_rest_client::RestClient::new(
                url::Url::parse(&harness.rest_url).unwrap(),
                ah_rest_client::AuthConfig::default(),
            ),
        };
        Self {
            home,
            workspace,
            provider,
            harness,
            sink,
        }
    }

    /// Run the production gateway proxy for `extension` (its policy loaded as
    /// `ah extensions connector-gateway` loads it) in front of the built
    /// binary started with `arguments`, send the agent's `messages` one at a
    /// time, and return each answer. The connector must exit cleanly.
    async fn drive(
        &self,
        log: &mut TestLog,
        extension: &str,
        arguments: &[String],
        messages: Vec<Value>,
    ) -> Vec<Value> {
        let policy = load_connector_policy(extension)
            .unwrap_or_else(|error| panic!("the built-in {extension} resolves: {error:#}"));
        let interceptor = Interceptor::new(extension, policy, SESSION).expect("a session");
        let (mut agent_writes, proxy_reads) = tokio::io::duplex(1 << 20);
        let (proxy_writes, agent_reads) = tokio::io::duplex(1 << 20);
        let mut answers = BufReader::new(agent_reads).lines();
        let agent = async {
            let mut transcript = Vec::new();
            let mut replies = Vec::new();
            for message in messages {
                transcript.push(format!(">> {message}"));
                agent_writes.write_all(format!("{message}\n").as_bytes()).await.unwrap();
                agent_writes.flush().await.unwrap();
                let line = tokio::time::timeout(Duration::from_secs(30), answers.next_line())
                    .await
                    .expect("the gateway answers in time")
                    .expect("readable")
                    .expect("an answer line");
                transcript.push(format!("<< {line}"));
                replies.push(serde_json::from_str::<Value>(&line).expect("a JSON answer"));
            }
            agent_writes.shutdown().await.unwrap();
            drop(agent_writes);
            (replies, transcript)
        };
        let (status, (replies, transcript)) = tokio::join!(
            run_proxy(
                &interceptor,
                &self.sink,
                common::binary(),
                arguments,
                proxy_reads,
                proxy_writes
            ),
            agent
        );
        log.note(&transcript.join("\n"));
        log.note(&format!(
            "The provider saw: {:#?}",
            self.provider.requests()
        ));
        assert!(
            status.expect("the gateway ran").success(),
            "the connector exited cleanly"
        );
        replies
    }
}

fn initialize_and_list() -> Vec<Value> {
    vec![
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "agent", "version": "0"}}}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
    ]
}

fn listed_tools(reply: &Value) -> Vec<String> {
    reply["result"]["tools"]
        .as_array()
        .unwrap_or_else(|| panic!("a tools/list answer: {reply}"))
        .iter()
        .map(|tool| tool["name"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_packaged_stripe_policy_passes_reads_refuses_forbidden_and_holds_refunds() {
    let mut log = TestLog::new("finance_gateway_policy", "stripe");
    let rig = Rig::start(
        finance_fixtures("stripe-reads.json"),
        &[("STRIPE_API_KEY", TOKEN)],
    )
    .await;

    // The policy, as `ah extensions connector-gateway --extension
    // stripe-finance` loads it: the built-in package.
    let policy =
        load_connector_policy("stripe-finance").expect("the built-in stripe-finance resolves");
    let refund_rule = policy
        .write_gated_tools
        .iter()
        .find(|rule| rule.tool == "stripe.refunds.create")
        .expect("the packaged refund rule");
    assert_eq!(refund_rule.amount_field.as_deref(), Some("$.amount_usd"));

    let arguments = ["stripe".to_string(), "--mode".into(), "write-gated".into()];
    let mut messages = initialize_and_list();
    messages.extend([
        json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "stripe.balance.get", "arguments": {}}}),
        json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "stripe.payouts.create", "arguments": {"amount": 100000}}}),
        json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {"name": "stripe.refunds.create",
               "arguments": {"charge": "ch_3MmlLrLkdIwHu7ix0snN0B15", "amount_usd": 150, "reason": "requested_by_customer"}}}),
    ]);
    let replies = rig.drive(&mut log, "stripe-finance", &arguments, messages).await;

    // tools/list through the gateway: the read and write tiers, never a
    // forbidden tool.
    let mut expected: Vec<String> = policy.read_only_tool_names().map(str::to_string).collect();
    expected.extend(policy.write_gated_tools.iter().map(|rule| rule.tool.clone()));
    assert_eq!(listed_tools(&replies[1]), expected);

    // The read reached Stripe and came back normalised.
    assert_eq!(replies[2]["result"]["isError"], false, "{}", replies[2]);
    assert_eq!(
        replies[2]["result"]["structuredContent"]["records"][0]["available"],
        "6666.70"
    );

    // The forbidden payout: refused by the gateway, never sent anywhere.
    assert_eq!(replies[3]["result"]["isError"], true, "{}", replies[3]);
    let refusal = replies[3]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(refusal.contains("forbidden"), "{refusal}");

    // The refund: held as a spend.approve proposal with its amount, and its
    // artifact written in the session's workspace.
    let held = &replies[4]["result"]["structuredContent"];
    assert_eq!(replies[4]["result"]["isError"], false, "{}", replies[4]);
    assert_eq!(held["status"], "proposal_queued");
    assert_eq!(held["approval_category"], "spend.approve");
    let artifact_path = held["artifact_path"].as_str().unwrap();
    assert!(
        artifact_path.starts_with("departments/finance/outbox/refunds/"),
        "{artifact_path}"
    );
    assert!(
        rig.workspace.path().join(artifact_path).is_file(),
        "the proposal artifact is in the workspace"
    );
    // The server's record: the refund under spend.approve, routed with the
    // amount `$.amount_usd` names, pending.
    let listed = rig.sink.client.list_proposals(Some("finance"), Some("pending")).await.unwrap();
    assert_eq!(listed.proposals.len(), 1);
    let proposal = &listed.proposals[0];
    assert_eq!(proposal.id, held["proposal_id"].as_str().unwrap());
    assert_eq!(proposal.tool, "stripe.refunds.create");
    assert_eq!(proposal.extension, "stripe-finance");
    assert_eq!(proposal.department, "finance");
    assert_eq!(proposal.approval_category, "spend.approve");
    assert_eq!(proposal.amount_usd, Some(150.0));
    assert_eq!(proposal.routing.category, "spend.approve");
    assert_eq!(proposal.routing.amount_usd, Some(150.0));
    assert_eq!(proposal.session_id.as_deref(), Some(SESSION));
    assert_eq!(proposal.arguments["charge"], "ch_3MmlLrLkdIwHu7ix0snN0B15");

    // Only the read reached the Stripe API, with the placeholder credential.
    let requests = rig.provider.requests();
    assert_eq!(requests.len(), 1, "{requests:#?}");
    assert_eq!(requests[0].path, "/v1/balance");
    assert_eq!(requests[0].tunnel.as_deref(), Some("api.stripe.com:443"));
    assert_eq!(
        requests[0].header("authorization"),
        Some(format!("Bearer {TOKEN}").as_str())
    );

    rig.harness.shutdown();
    drop(rig.home);
}

/// Operator option 4 (2026-11-21): a session's QuickBooks read is held, not
/// run. Through the production gateway with the packaged
/// `quickbooks-accounting` policy, in front of the built binary started as
/// the manifest starts it, with no QuickBooks credential anywhere in the
/// session's environment: `tools/list` offers every QuickBooks tool, each
/// read the agent calls (the chart of accounts, the balance sheet) is held by
/// the REST server as a pending `spend.approve` proposal with no amount,
/// under the reads' `artifact_dir` in the session's workspace, and nothing at
/// all reaches the QuickBooks API.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_packaged_quickbooks_policy_holds_every_read_and_sends_nothing() {
    let mut log = TestLog::new("finance_gateway_policy", "quickbooks");
    // The replay could answer every read: nothing must ask it.
    let rig = Rig::start(finance_fixtures("quickbooks-reads.json"), &[]).await;
    assert!(
        std::env::var_os("QUICKBOOKS_ACCESS_TOKEN").is_none(),
        "the session holds no QuickBooks credential"
    );

    let arguments = [
        "quickbooks".to_string(),
        "--mode".into(),
        "write-gated".into(),
    ];
    let realm = "9130357766900456";
    let mut messages = initialize_and_list();
    messages.extend([
        json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "quickbooks.accounts.list",
               "arguments": {"realm_id": realm, "max_results": 2}}}),
        json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "quickbooks.reports.balance_sheet",
               "arguments": {"realm_id": realm, "end_date": "2026-10-31"}}}),
    ]);
    let replies = rig.drive(&mut log, "quickbooks-accounting", &arguments, messages).await;

    // Every tool is offered, and every one is write-gated.
    let policy = load_connector_policy("quickbooks-accounting").unwrap();
    assert!(
        policy.read_only_tools.is_empty(),
        "QuickBooks has no read tier: {:?}",
        policy.read_only_tools
    );
    let expected: Vec<String> =
        policy.write_gated_tools.iter().map(|rule| rule.tool.clone()).collect();
    assert_eq!(listed_tools(&replies[1]), expected);

    let mut held_ids = Vec::new();
    for (reply, tool) in [
        (&replies[2], "quickbooks.accounts.list"),
        (&replies[3], "quickbooks.reports.balance_sheet"),
    ] {
        assert_eq!(reply["result"]["isError"], false, "{tool}: {reply}");
        let held = &reply["result"]["structuredContent"];
        assert_eq!(held["status"], "proposal_queued", "{tool}: {reply}");
        assert_eq!(held["approval_category"], "spend.approve", "{tool}");
        let artifact_path = held["artifact_path"].as_str().unwrap();
        assert!(
            artifact_path.starts_with("departments/finance/inbox/quickbooks/reads/"),
            "{tool}: {artifact_path}"
        );
        assert!(
            rig.workspace.path().join(artifact_path).is_file(),
            "{tool}: the proposal artifact is in the workspace"
        );
        held_ids.push(held["proposal_id"].as_str().unwrap().to_string());
    }

    let listed = rig.sink.client.list_proposals(Some("finance"), Some("pending")).await.unwrap();
    let mut tools: Vec<(&str, &str, Option<f64>)> = listed
        .proposals
        .iter()
        .map(|proposal| {
            (
                proposal.tool.as_str(),
                proposal.approval_category.as_str(),
                proposal.amount_usd,
            )
        })
        .collect();
    tools.sort_unstable_by(|a, b| a.0.cmp(b.0));
    assert_eq!(
        tools,
        [
            ("quickbooks.accounts.list", "spend.approve", None),
            ("quickbooks.reports.balance_sheet", "spend.approve", None),
        ]
    );
    for proposal in &listed.proposals {
        assert!(held_ids.contains(&proposal.id), "{proposal:?}");
        assert_eq!(proposal.extension, "quickbooks-accounting");
        assert_eq!(proposal.session_id.as_deref(), Some(SESSION));
    }

    // Nothing reached Intuit: no tunnel, no request.
    assert!(
        rig.provider.requests().is_empty(),
        "{:#?}",
        rig.provider.requests()
    );
    assert!(
        rig.provider.connects().is_empty(),
        "{:?}",
        rig.provider.connects()
    );

    // The manifest starts the server exactly so.
    assert_eq!(
        common::manifest_server_args("quickbooks-accounting"),
        arguments,
        "the packaged quickbooks server runs write-gated, with no mode option"
    );

    rig.harness.shutdown();
    drop(rig.home);
}
