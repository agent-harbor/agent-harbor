// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The packaged `docusign-pandadoc-legal` policy enforced on the real
//! connector (milestone M6): the production Connector Tool Gateway proxy
//! (`ah_cli::extensions::gateway::run_proxy`, with the policy loaded the way
//! `ah extensions connector-gateway` loads it, from the built-in Extension)
//! in front of the built `ah-mcp-connector` binary started with the
//! manifest's own arguments (`docusign-pandadoc --mode read-only`). A read
//! of the PandaDoc intake queue passes through to PandaDoc, a forbidden
//! document deletion is refused by the gateway without reaching anything,
//! and a draft from an approved template and a send for signature, which no
//! tier names while operator decision O is open, are refused as
//! unclassified: no proposal is held by the real REST server and nothing
//! reaches PandaDoc.
//!
//! This drives the gateway directly rather than through `ah <agent> --with
//! docusign-pandadoc-legal`, so that the proposal store can be inspected.
//!
//! What is a stand-in, and why:
//!
//! - **The PandaDoc API is a fixture replay** inside an `InterceptingProxy`
//!   (`HTTPS_PROXY` and a per-test CA bundle reach `api.pandadoc.com`
//!   without a network or an account). Its answers are hand-authored from
//!   the PandaDoc API reference (`tests/fixtures/legal/pandadoc-reads.json`).
//!   Only a recorder at the API can show that no write reached it.
//! - **The REST server is the crate's `RestHarness`** over an in-memory
//!   database with a stand-in task controller, exactly as the gateway's own
//!   end-to-end tests (`crates/ah-cli/tests/connector_gateway_cli.rs`) hold
//!   proposals; the session the proposal is bound to is inserted as a launch
//!   registers one. The proposal store is real; that it holds nothing is
//!   the claim.
//! - **The credentials are broker placeholders**, the values a brokered
//!   session holds.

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
use common::{TestLog, legal_fixtures};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};

const SESSION: &str = "session-legal-m6";
const TOKEN: &str = "ah_broker_ref:pandadoc:pandadoc-oauth";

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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_packaged_legal_policy_passes_reads_and_refuses_deletion_drafts_and_sends() {
    let mut log = TestLog::new("legal_gateway_policy", "docusign_pandadoc");
    // nextest runs each test in its own process, so this process's
    // environment is the test's own: the Extension store (an empty `$AH_HOME`,
    // so the built-in manifest is what resolves) and what the connector
    // inherits from the gateway that spawns it.
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let ca = TestCa::generate().unwrap();
    let ca_path = home.path().join("session-ca.pem");
    std::fs::write(&ca_path, ca.certificate_pem()).unwrap();
    let pandadoc = InterceptingProxy::start(ca, legal_fixtures("pandadoc-reads.json"))
        .await
        .unwrap();
    // SAFETY: set before any thread of this test reads the environment; the
    // test process runs this test alone.
    unsafe {
        std::env::set_var("AH_HOME", home.path());
        std::env::set_var("HTTPS_PROXY", pandadoc.proxy_url());
        std::env::set_var("SSL_CERT_FILE", &ca_path);
        std::env::set_var("PANDADOC_ACCESS_TOKEN", TOKEN);
        std::env::set_var(
            "DOCUSIGN_ACCESS_TOKEN",
            "ah_broker_ref:docusign:docusign-oauth",
        );
    }

    // The policy, as `ah extensions connector-gateway --extension
    // docusign-pandadoc-legal` loads it: the built-in package.
    let policy = load_connector_policy("docusign-pandadoc-legal")
        .expect("the built-in docusign-pandadoc-legal resolves");
    assert!(
        policy.write_gated_tools.is_empty(),
        "no write tier while decision O is open"
    );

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
    let mut session = ah_local_db::SessionRecord::new(SESSION, "running", "2026-11-15T00:00:00Z");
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

    let interceptor = Interceptor::new(
        "docusign-pandadoc-legal",
        policy.clone(),
        Some(SESSION.to_string()),
    );
    let (mut agent_writes, proxy_reads) = tokio::io::duplex(1 << 20);
    let (proxy_writes, agent_reads) = tokio::io::duplex(1 << 20);
    // The connector's command line, exactly as the built-in manifest gives it.
    let arguments = common::manifest_server_args("docusign-pandadoc-legal");
    assert_eq!(arguments, ["docusign-pandadoc", "--mode", "read-only"]);
    let mut answers = BufReader::new(agent_reads).lines();

    let agent = async {
        let mut transcript = Vec::new();
        let mut replies = Vec::new();
        for message in [
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "agent", "version": "0"}}}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
            json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "pandadoc.documents.list",
                   "arguments": {"status": "draft", "query": "MSA", "count": 2}}}),
            json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "pandadoc.documents.delete", "arguments": {"document_id": "msFYActMfJHqNTKH8YSvF1"}}}),
            json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {"name": "pandadoc.documents.create_from_template",
                   "arguments": {"name": "Initech MSA", "template_id": "tmplMSA2026", "recipients": [{"email": "legal@initech.example", "role": "Client"}]}}}),
            json!({"jsonrpc": "2.0", "id": 6, "method": "tools/call", "params": {"name": "pandadoc.documents.send",
                   "arguments": {"document_id": "msFYActMfJHqNTKH8YSvF1", "message": "Please sign"}}}),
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
    log.note(&format!("PandaDoc API saw: {:#?}", pandadoc.requests()));
    assert!(
        status.expect("the gateway ran").success(),
        "the connector exited cleanly"
    );

    // tools/list through the gateway: the read tier, never a forbidden or
    // unclassified tool.
    let listed: Vec<&str> = replies[1]["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    let expected: Vec<&str> = policy.read_only_tool_names().collect();
    assert_eq!(listed, expected);

    // The read reached PandaDoc and came back normalised.
    assert_eq!(replies[2]["result"]["isError"], false, "{}", replies[2]);
    assert_eq!(
        replies[2]["result"]["structuredContent"]["records"][0]["name"],
        "Acme MSA"
    );

    // The forbidden deletion: refused by the gateway, never sent anywhere.
    assert_eq!(replies[3]["result"]["isError"], true, "{}", replies[3]);
    let refusal = replies[3]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(refusal.contains("forbidden"), "{refusal}");

    // The draft and the send: no tier names them (operator decision O is
    // open), so the gateway refuses each as unclassified, holds no proposal
    // and sends nothing.
    for reply in &replies[4..6] {
        assert_eq!(reply["result"]["isError"], true, "{reply}");
        let unlisted = reply["result"]["content"][0]["text"].as_str().unwrap();
        assert!(unlisted.contains("does not classify it"), "{unlisted}");
    }
    let held = sink.client.list_proposals(None, None).await.unwrap();
    assert!(held.proposals.is_empty(), "{:#?}", held.proposals);
    assert!(
        !workspace.path().join("departments").exists(),
        "no proposal artifact was written"
    );

    // Only the read reached PandaDoc, with the placeholder credential.
    let requests = pandadoc.requests();
    assert_eq!(requests.len(), 1, "{requests:#?}");
    assert_eq!(
        requests[0].path,
        "/public/v1/documents?count=2&page=1&order_by=-date_modified&status=0&q=MSA"
    );
    assert_eq!(requests[0].tunnel.as_deref(), Some("api.pandadoc.com:443"));
    assert_eq!(
        requests[0].header("authorization"),
        Some(format!("Bearer {TOKEN}").as_str())
    );

    harness.shutdown();
}
