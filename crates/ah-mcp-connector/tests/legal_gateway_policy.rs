// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The packaged `docusign-pandadoc-legal` policy enforced on the real
//! connector (milestone M6): the production Connector Tool Gateway proxy
//! (`ah_cli::extensions::gateway::run_proxy`, with the policy loaded the way
//! `ah extensions connector-gateway` loads it, from the built-in Extension)
//! in front of the built `ah-mcp-connector` binary started with the
//! manifest's own arguments in the default mode
//! (`docusign-pandadoc --mode ${options.access_mode}`, which resolves to
//! `write-gated`). A read of the PandaDoc intake queue passes through to
//! PandaDoc, a forbidden document deletion and a tool no tier names are
//! refused by the gateway without reaching anything or holding a proposal,
//! and a DocuSign draft envelope and envelope send, in the write tier since
//! slice S3a of M6's write tools, are held as proposals by the real REST
//! server; nothing reaches a provider but the read.
//!
//! `the_packaged_legal_policies_hold_writes_by_capability` puts the same
//! gateway in front of the connectors whose write tier is built (Notion
//! since M6 S1, PandaDoc since M6 S2, DocuSign since M6 S3a) in their
//! default `write-gated` mode: each write is held as a pending proposal
//! under its capability's bundle, and nothing reaches the provider.
//!
//! This drives the gateway directly rather than through `ah <agent> --with
//! docusign-pandadoc-legal`, so that the proposal store can be inspected.
//!
//! What is a stand-in, and why:
//!
//! - **The PandaDoc and Notion APIs are fixture replays** inside an `InterceptingProxy`
//!   (`HTTPS_PROXY` and a per-test CA bundle reach `api.pandadoc.com`
//!   without a network or an account). Its answers are hand-authored from
//!   the PandaDoc and Notion API references
//!   (`tests/fixtures/legal/pandadoc-reads.json`, `pandadoc-writes.json`,
//!   `notion-writes.json`, and `docusign-writes.json`, whose answers no
//!   production build could reach, since it has no DocuSign client).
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
    assert_eq!(
        policy
            .write_gated_tools
            .iter()
            .map(|rule| rule.tool.as_str())
            .collect::<Vec<_>>(),
        ah_mcp_connector::connectors::docusign_pandadoc::WRITE_TOOLS,
        "the write tier is the PandaDoc writes (S2) then the DocuSign writes (S3a)"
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
    // The connector's command line, as the built-in manifest gives it with
    // its `access_mode` option at the default.
    assert_eq!(
        common::manifest_server_args("docusign-pandadoc-legal"),
        ["docusign-pandadoc", "--mode", "${options.access_mode}"]
    );
    let arguments = [
        "docusign-pandadoc".to_string(),
        "--mode".into(),
        "write-gated".into(),
    ];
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
            json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {"name": "docusign.envelopes.create_draft",
                   "arguments": {"account_id": "8f1c2d3e-4a5b-4c6d-8e7f-9a0b1c2d3e4f", "template_id": "tmpl-nda", "email_subject": "Please sign: Initech NDA",
                                 "template_roles": [{"role_name": "Client", "name": "Peter Gibbons", "email": "legal@initech.example"}]}}}),
            json!({"jsonrpc": "2.0", "id": 6, "method": "tools/call", "params": {"name": "docusign.envelopes.send",
                   "arguments": {"account_id": "8f1c2d3e-4a5b-4c6d-8e7f-9a0b1c2d3e4f", "envelope_id": "e-1"}}}),
            // A DocuSign tool no tier names: unclassified.
            json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {"name": "docusign.envelopes.void",
                   "arguments": {"account_id": "8f1c2d3e-4a5b-4c6d-8e7f-9a0b1c2d3e4f", "envelope_id": "e-1"}}}),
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

    // tools/list through the gateway: the read tier then the write tier,
    // never a forbidden or unclassified tool.
    let listed: Vec<&str> = replies[1]["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    let mut expected: Vec<&str> = policy.read_only_tool_names().collect();
    expected.extend(policy.write_gated_tools.iter().map(|rule| rule.tool.as_str()));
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

    // The DocuSign draft and send (changed with M6 S3a: until then no tier
    // named them and the gateway refused each as unclassified, holding no
    // proposal). They are now held under `legal.approve`, with their
    // artifacts in the rules' directories, and sent nowhere.
    let mut held_ids = Vec::new();
    for (reply, (tool, artifact_dir)) in replies[4..6].iter().zip([
        (
            "docusign.envelopes.create_draft",
            "departments/legal/outbox/contract-drafts/",
        ),
        (
            "docusign.envelopes.send",
            "departments/legal/outbox/signature-requests/",
        ),
    ]) {
        assert_eq!(reply["result"]["isError"], false, "{tool}: {reply}");
        let held = &reply["result"]["structuredContent"];
        assert_eq!(held["status"], "proposal_queued", "{tool}: {reply}");
        assert_eq!(held["approval_category"], "legal.approve", "{tool}");
        let artifact = held["artifact_path"].as_str().unwrap();
        assert!(artifact.starts_with(artifact_dir), "{tool}: {artifact}");
        assert!(workspace.path().join(artifact).is_file(), "{tool}");
        held_ids.push(held["proposal_id"].as_str().unwrap().to_string());
    }
    // A tool no tier names is still refused as unclassified, with no
    // proposal held for it.
    assert_eq!(replies[6]["result"]["isError"], true, "{}", replies[6]);
    let unlisted = replies[6]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(unlisted.contains("does not classify it"), "{unlisted}");
    let held = sink.client.list_proposals(None, None).await.unwrap();
    let mut shown: Vec<(&str, &str)> =
        held.proposals.iter().map(|p| (p.id.as_str(), p.tool.as_str())).collect();
    shown.sort_unstable();
    let mut expected_held = vec![
        (held_ids[0].as_str(), "docusign.envelopes.create_draft"),
        (held_ids[1].as_str(), "docusign.envelopes.send"),
    ];
    expected_held.sort_unstable();
    assert_eq!(
        shown, expected_held,
        "only the DocuSign draft and send are held"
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

/// The packaged policies hold each legal write by its rule's capability
/// (`specs/Department-SaaS-Connectors.md` § Legal and knowledge connector
/// handlers, "Write tools"; § Capabilities and Grant Bundles for Connector
/// Tool Calls). Through the production gateway with the built-in policy, in
/// front of the binary started in the manifest's default `write-gated` mode,
/// each write tool is held as a pending proposal on the real server under
/// its capability's bundle, with its artifact in the session's workspace;
/// nothing reaches the provider; a deletion is still refused.
///
/// Slice S1 covers `notion-knowledge`: `notion.pages.update` and
/// `notion.databases.create_row` under `knowledge.write`, bundle
/// `publication.approve`. Slice S2 covers the PandaDoc writes of
/// `docusign-pandadoc-legal`: `pandadoc.documents.create_from_template`
/// under `contracts.draft` and `pandadoc.documents.send` under
/// `contracts.send`, both bundle `legal.approve`; slice S3a its DocuSign
/// writes, `docusign.envelopes.create_draft` under `contracts.draft` and
/// `docusign.envelopes.send` under `contracts.send`. The Google Workspace
/// slice adds its own to [`HELD_WRITES`].
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_packaged_legal_policies_hold_writes_by_capability() {
    /// One write to hold: the tool, its arguments, its capability, bundle
    /// and artifact directory.
    type HeldWrite = (
        &'static str,
        fn() -> Value,
        &'static str,
        &'static str,
        &'static str,
    );
    /// One connector: its Extension, handler, credential variable and the
    /// writes to hold; and a forbidden tool with arguments.
    struct HeldWrites {
        extension: &'static str,
        handler: &'static str,
        credential_env: &'static str,
        writes: &'static [HeldWrite],
        forbidden: (&'static str, fn() -> Value),
    }
    const HELD_WRITES: &[HeldWrites] = &[
        HeldWrites {
            extension: "notion-knowledge",
            handler: "notion",
            credential_env: "NOTION_ACCESS_TOKEN",
            writes: &[
                (
                    "notion.pages.update",
                    || json!({"page_id": "7a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d", "properties": {"Status": {"status": {"name": "Under review"}}}}),
                    "knowledge.write",
                    "publication.approve",
                    "departments/ops/outbox/notion-page-updates/",
                ),
                (
                    "notion.databases.create_row",
                    || json!({"database_id": "0f1e2d3c-4b5a-4968-8776-5a4b3c2d1e0f", "properties": {"Name": {"title": [{"text": {"content": "Initech"}}]}}}),
                    "knowledge.write",
                    "publication.approve",
                    "departments/ops/outbox/notion-rows/",
                ),
            ],
            forbidden: (
                "notion.pages.archive",
                || json!({"page_id": "7a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d"}),
            ),
        },
        HeldWrites {
            extension: "docusign-pandadoc-legal",
            handler: "docusign-pandadoc",
            credential_env: "PANDADOC_ACCESS_TOKEN",
            writes: &[
                (
                    "pandadoc.documents.create_from_template",
                    || {
                        json!({"template_id": "hryJY9mqYZHjQCYQuSjRQg", "name": "Globex NDA",
                              "recipients": [{"email": "bill@globex.example", "role": "Client"}]})
                    },
                    "contracts.draft",
                    "legal.approve",
                    "departments/legal/outbox/contract-drafts/",
                ),
                (
                    "pandadoc.documents.send",
                    || {
                        json!({"document_id": "msFYActMfJHqNTKH8YSvF1", "subject": "Please sign: Acme MSA",
                              "message": "Hello Jordan,\nthe MSA is ready for your signature."})
                    },
                    "contracts.send",
                    "legal.approve",
                    "departments/legal/outbox/signature-requests/",
                ),
                (
                    "docusign.envelopes.create_draft",
                    || {
                        json!({"account_id": "8f1c2d3e-4a5b-4c6d-8e7f-9a0b1c2d3e4f",
                              "template_id": "b7c1d2e3-f4a5-4b6c-8d7e-9f0a1b2c3d4e",
                              "email_subject": "Please sign: Initech NDA",
                              "template_roles": [{"role_name": "Client", "name": "Peter Gibbons", "email": "peter@initech.example"}]})
                    },
                    "contracts.draft",
                    "legal.approve",
                    "departments/legal/outbox/contract-drafts/",
                ),
                (
                    "docusign.envelopes.send",
                    || {
                        json!({"account_id": "8f1c2d3e-4a5b-4c6d-8e7f-9a0b1c2d3e4f",
                              "envelope_id": "93be49ab-afa0-4adf-933c-f752070d71ec"})
                    },
                    "contracts.send",
                    "legal.approve",
                    "departments/legal/outbox/signature-requests/",
                ),
            ],
            forbidden: (
                "pandadoc.documents.delete",
                || json!({"document_id": "msFYActMfJHqNTKH8YSvF1"}),
            ),
        },
    ];

    let mut log = TestLog::new("legal_gateway_policy", "held_writes");
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let ca = TestCa::generate().unwrap();
    let ca_path = home.path().join("session-ca.pem");
    std::fs::write(&ca_path, ca.certificate_pem()).unwrap();
    // The replay would answer every write, so only its recorder can show
    // that none was sent.
    let mut replay = legal_fixtures("notion-writes.json");
    replay.0.extend(legal_fixtures("pandadoc-writes.json").0);
    replay.0.extend(legal_fixtures("docusign-writes.json").0);
    let providers = InterceptingProxy::start(ca, replay).await.unwrap();
    // SAFETY: set before any thread of this test reads the environment; the
    // test process runs this test alone (nextest).
    unsafe {
        std::env::set_var("AH_HOME", home.path());
        std::env::set_var("HTTPS_PROXY", providers.proxy_url());
        std::env::set_var("SSL_CERT_FILE", &ca_path);
        for connector in HELD_WRITES {
            std::env::set_var(
                connector.credential_env,
                format!("ah_broker_ref:{}:session", connector.handler),
            );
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
    let harness = RestHarness::start_with_config(Arc::new(TestTaskController::new()), config).await;
    let mut session = ah_local_db::SessionRecord::new(SESSION, "running", "2026-11-29T00:00:00Z");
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

    let mut held_ids = Vec::new();
    for connector in HELD_WRITES {
        let policy = load_connector_policy(connector.extension)
            .unwrap_or_else(|e| panic!("the built-in {} resolves: {e}", connector.extension));
        // The manifest starts its server in the mode its `access_mode`
        // option selects, whose default is `write-gated`.
        assert_eq!(
            common::manifest_server_args(connector.extension),
            [connector.handler, "--mode", "${options.access_mode}"]
        );
        for (tool, _, capability, bundle, _) in connector.writes {
            let rule = policy
                .write_gated_tools
                .iter()
                .find(|rule| rule.tool == *tool)
                .unwrap_or_else(|| panic!("{}: a rule for {tool}", connector.extension));
            assert_eq!(rule.capability, *capability, "{tool}");
            assert_eq!(rule.approval_category(), Some(*bundle), "{tool}");
            assert_eq!(rule.amount_field, None, "{tool}");
        }
        let interceptor = Interceptor::new(
            connector.extension,
            policy.clone(),
            Some(SESSION.to_string()),
        );
        let arguments = [
            connector.handler.to_string(),
            "--mode".into(),
            "write-gated".into(),
        ];
        let (mut agent_writes, proxy_reads) = tokio::io::duplex(1 << 20);
        let (proxy_writes, agent_reads) = tokio::io::duplex(1 << 20);
        let mut answers = BufReader::new(agent_reads).lines();
        let mut messages = vec![
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "agent", "version": "0"}}}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
            json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": connector.forbidden.0, "arguments": (connector.forbidden.1)()}}),
        ];
        for (i, (tool, arguments, ..)) in connector.writes.iter().enumerate() {
            messages.push(
                json!({"jsonrpc": "2.0", "id": 4 + i, "method": "tools/call",
                                 "params": {"name": tool, "arguments": arguments()}}),
            );
        }
        let agent = async {
            let mut transcript = Vec::new();
            let mut replies = Vec::new();
            for message in &messages {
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
        assert!(
            status.expect("the gateway ran").success(),
            "{}: the connector exited cleanly",
            connector.extension
        );

        // tools/list through the gateway: the read tier, then the write tier.
        let listed: Vec<&str> = replies[1]["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect();
        let mut expected: Vec<&str> = policy.read_only_tool_names().collect();
        expected.extend(policy.write_gated_tools.iter().map(|rule| rule.tool.as_str()));
        assert_eq!(listed, expected, "{}", connector.extension);

        // The forbidden tool: refused by the gateway, never sent anywhere.
        assert_eq!(replies[2]["result"]["isError"], true, "{}", replies[2]);
        let refusal = replies[2]["result"]["content"][0]["text"].as_str().unwrap();
        assert!(refusal.contains("forbidden"), "{refusal}");

        // Each write: held under its capability's bundle, its artifact in
        // the workspace under the rule's directory.
        for (reply, (tool, arguments, _, bundle, artifact_dir)) in
            replies[3..].iter().zip(connector.writes.iter())
        {
            assert_eq!(reply["result"]["isError"], false, "{tool}: {reply}");
            let held = &reply["result"]["structuredContent"];
            assert_eq!(held["status"], "proposal_queued", "{tool}: {reply}");
            assert_eq!(held["approval_category"], *bundle, "{tool}");
            let artifact = held["artifact_path"].as_str().unwrap();
            assert!(artifact.starts_with(artifact_dir), "{tool}: {artifact}");
            assert!(
                workspace.path().join(artifact).is_file(),
                "{tool}: the proposal artifact is in the workspace"
            );
            let id = held["proposal_id"].as_str().unwrap().to_string();
            let shown = sink.client.get_proposal(&id).await.expect("the held proposal");
            assert_eq!(shown.tool, *tool);
            assert_eq!(shown.extension, connector.extension);
            assert_eq!(shown.approval_category, *bundle);
            assert_eq!(shown.routing.category, *bundle);
            assert_eq!(shown.amount_usd, None);
            assert_eq!(shown.session_id.as_deref(), Some(SESSION));
            assert_eq!(shown.arguments, arguments());
            assert_eq!(shown.execution.state, "not_started", "{tool}");
            held_ids.push(id);
        }
    }

    let pending = sink.client.list_proposals(None, Some("pending")).await.unwrap();
    let mut pending_ids: Vec<&str> = pending.proposals.iter().map(|p| p.id.as_str()).collect();
    pending_ids.sort_unstable();
    let mut expected_ids: Vec<&str> = held_ids.iter().map(String::as_str).collect();
    expected_ids.sort_unstable();
    assert_eq!(
        pending_ids, expected_ids,
        "exactly the held writes are pending"
    );

    // Nothing reached a provider, not even a tunnel.
    log.note(&format!("The providers saw: {:#?}", providers.requests()));
    assert!(
        providers.requests().is_empty(),
        "{:#?}",
        providers.requests()
    );
    assert!(
        providers.connects().is_empty(),
        "{:?}",
        providers.connects()
    );

    harness.shutdown();
}
