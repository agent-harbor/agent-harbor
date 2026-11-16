// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The packaged `stripe-finance` policy enforced on the real connector
//! (milestone M4): the production Connector Tool Gateway proxy
//! (`ah_cli::extras::gateway::run_proxy`, with the policy loaded the way
//! `ah extensions connector-gateway` loads it, from the built-in Extension)
//! in front of the built `ah-mcp-connector stripe --mode write-gated`
//! binary. A read passes through to the Stripe API, a forbidden tool is
//! refused by the gateway without reaching anything, and a refund is held as
//! a `spend.approve` proposal by a real REST server, its amount routed
//! against the spend envelope, with no request to Stripe.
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
//!   holds.

mod common;

use std::sync::Arc;
use std::time::Duration;

use ah_cli::extras::gateway::{Interceptor, ProposalSink, load_connector_policy, run_proxy};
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
    async fn hold(&self, request: CreateProposalRequest) -> Result<CreateProposalResponse, String> {
        self.client.create_proposal(&request).await.map_err(|error| error.to_string())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_packaged_stripe_policy_passes_reads_refuses_forbidden_and_holds_refunds() {
    let mut log = TestLog::new("finance_gateway_policy", "stripe");
    // nextest runs each test in its own process, so this process's
    // environment is the test's own: the Extension store (an empty `$AH_HOME`,
    // so the built-in manifest is what resolves) and what the connector
    // inherits from the gateway that spawns it.
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let ca = TestCa::generate().unwrap();
    let ca_path = home.path().join("session-ca.pem");
    std::fs::write(&ca_path, ca.certificate_pem()).unwrap();
    let stripe = InterceptingProxy::start(ca, finance_fixtures("stripe-reads.json"))
        .await
        .unwrap();
    // SAFETY: set before any thread of this test reads the environment; the
    // test process runs this test alone.
    unsafe {
        std::env::set_var("AH_HOME", home.path());
        std::env::set_var("HTTPS_PROXY", stripe.proxy_url());
        std::env::set_var("SSL_CERT_FILE", &ca_path);
        std::env::set_var("STRIPE_API_KEY", TOKEN);
    }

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
    let harness = RestHarness::start_with_config(Arc::new(TestTaskController::new()), config).await;
    let mut session = ah_local_db::SessionRecord::new(SESSION, "running", "2026-11-14T00:00:00Z");
    session.workspace_path = Some(workspace.path().to_string_lossy().into_owned());
    ah_local_db::SessionStore::for_database(&harness.db, &ah_local_db::TenantContext::default())
        .insert(&session)
        .await
        .expect("session row");
    let sink = ServerSink {
        client: ah_rest_client::RestClient::new(
            url::Url::parse(&harness.rest_url).unwrap(),
            ah_rest_client::AuthConfig::default(),
        ),
    };

    let interceptor = Interceptor::new("stripe-finance", policy.clone(), Some(SESSION.to_string()));
    let (mut agent_writes, proxy_reads) = tokio::io::duplex(1 << 20);
    let (proxy_writes, agent_reads) = tokio::io::duplex(1 << 20);
    let arguments = ["stripe".to_string(), "--mode".into(), "write-gated".into()];
    let mut answers = BufReader::new(agent_reads).lines();

    let agent = async {
        let mut transcript = Vec::new();
        let mut replies = Vec::new();
        for message in [
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "agent", "version": "0"}}}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
            json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "stripe.balance.get", "arguments": {}}}),
            json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "stripe.payouts.create", "arguments": {"amount": 100000}}}),
            json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {"name": "stripe.refunds.create",
                   "arguments": {"charge": "ch_3MmlLrLkdIwHu7ix0snN0B15", "amount_usd": 150, "reason": "requested_by_customer"}}}),
        ] {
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
            &sink,
            common::binary(),
            &arguments,
            proxy_reads,
            proxy_writes
        ),
        agent
    );
    log.note(&transcript.join("\n"));
    log.note(&format!("Stripe API saw: {:#?}", stripe.requests()));
    assert!(
        status.expect("the gateway ran").success(),
        "the connector exited cleanly"
    );

    // tools/list through the gateway: the read and write tiers, never a
    // forbidden tool.
    let listed: Vec<&str> = replies[1]["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    let mut expected: Vec<&str> = policy.read_only_tools.iter().map(String::as_str).collect();
    expected.extend(policy.write_gated_tools.iter().map(|rule| rule.tool.as_str()));
    assert_eq!(listed, expected);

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
        workspace.path().join(artifact_path).is_file(),
        "the proposal artifact is in the workspace"
    );
    // The server's record: the refund under spend.approve, routed with the
    // amount `$.amount_usd` names, pending.
    let listed = sink.client.list_proposals(Some("finance"), Some("pending")).await.unwrap();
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
    let requests = stripe.requests();
    assert_eq!(requests.len(), 1, "{requests:#?}");
    assert_eq!(requests[0].path, "/v1/balance");
    assert_eq!(requests[0].tunnel.as_deref(), Some("api.stripe.com:443"));
    assert_eq!(
        requests[0].header("authorization"),
        Some(format!("Bearer {TOKEN}").as_str())
    );

    harness.shutdown();
}
