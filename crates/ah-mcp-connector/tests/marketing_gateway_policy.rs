// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The packaged `cms-social-publisher` policy enforced on the real connector
//! (milestone M5): the production Connector Tool Gateway proxy
//! (`ah_cli::extensions::gateway::run_proxy`, with the policy loaded the way
//! `ah extensions connector-gateway` loads it, from the built-in Extension)
//! in front of the built `ah-mcp-connector cms-social --mode write-gated`
//! binary. An X read passes through to X with the session's X credential;
//! a read of the WordPress.com publishing queue is held as a
//! `publication.approve` proposal, because the session holds no WordPress.com
//! credential and every WordPress.com call is an approved call (operator
//! option 2, 2026-11-23; `specs/Department-SaaS-Connectors.md` § Marketing
//! and CRM connector handlers, "WordPress.com: every call is an approved
//! call"); a forbidden post deletion is refused by the gateway without
//! reaching anything; a live publication is held as a `publication.approve`
//! proposal by a real REST server; nothing reaches WordPress.com; and a
//! staging draft, which no tier names while operator decision P is open, is
//! refused as unclassified.
//!
//! This drives the gateway directly rather than through `ah <agent> --with
//! cms-social-publisher`: a launch refuses this connector until credential
//! brokering lands (operator decision C, asserted in `ah-extensions`'
//! built-in tests).
//!
//! What is a stand-in, and why:
//!
//! - **The WordPress.com and X APIs are a fixture replay** inside an
//!   `InterceptingProxy` (the framework's credential-free fixture mode:
//!   `HTTPS_PROXY` and a per-test CA bundle reach `public-api.wordpress.com`
//!   and `api.x.com` without a network or an account). Its answers are
//!   hand-authored from the WordPress.com and X API references
//!   (`tests/fixtures/marketing/cms-social-reads.json`); the replay could
//!   answer the queue read. Only a recorder at the API can show that the
//!   held read and the publication never reached WordPress.com.
//! - **The REST server is the crate's `RestHarness`** over an in-memory
//!   database with a stand-in task controller, exactly as the gateway's own
//!   end-to-end tests (`crates/ah-cli/tests/connector_gateway_cli.rs`) hold
//!   proposals; the session the proposal is bound to is inserted as a launch
//!   registers one. The proposal store, routing and artifact are real.
//! - **The X credential is a broker placeholder**, the value a brokered
//!   session holds; there is no WordPress.com credential in the session's
//!   environment at all.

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
use common::{TestLog, marketing_fixtures};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};

const SESSION: &str = "session-marketing-m5";
const X_TOKEN: &str = "ah_broker_ref:x:x-oauth";
const SITE: &str = "example.wordpress.com";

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
async fn the_packaged_cms_policy_passes_reads_refuses_deletion_and_holds_publication() {
    // WordPress.com reads are held (operator option 2); X's pass.
    let mut log = TestLog::new("marketing_gateway_policy", "cms_social");
    // nextest runs each test in its own process, so this process's
    // environment is the test's own: the Extension store (an empty `$AH_HOME`,
    // so the built-in manifest is what resolves) and what the connector
    // inherits from the gateway that spawns it.
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let ca = TestCa::generate().unwrap();
    let ca_path = home.path().join("session-ca.pem");
    std::fs::write(&ca_path, ca.certificate_pem()).unwrap();
    let providers = InterceptingProxy::start(ca, marketing_fixtures("cms-social-reads.json"))
        .await
        .unwrap();
    // SAFETY: set before any thread of this test reads the environment; the
    // test process runs this test alone.
    unsafe {
        std::env::set_var("AH_HOME", home.path());
        std::env::set_var("HTTPS_PROXY", providers.proxy_url());
        std::env::set_var("SSL_CERT_FILE", &ca_path);
        std::env::set_var("X_ACCESS_TOKEN", X_TOKEN);
        std::env::remove_var("WORDPRESS_COM_ACCESS_TOKEN");
    }

    // The policy, as `ah extensions connector-gateway --extension
    // cms-social-publisher` loads it: the built-in package.
    let policy = load_connector_policy("cms-social-publisher")
        .expect("the built-in cms-social-publisher resolves");
    let publish_rule = policy
        .write_gated_tools
        .iter()
        .find(|rule| rule.tool == "wordpress.posts.publish")
        .expect("the packaged publication rule");
    assert_eq!(publish_rule.capability, "cms.publish.public");
    assert_eq!(
        publish_rule.approval_category(),
        Some("publication.approve")
    );
    assert_eq!(publish_rule.amount_field, None);
    assert!(
        !policy.read_only_tool_names().any(|tool| tool == "wordpress.posts.list"),
        "the WordPress.com read is not read-only"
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

    let interceptor = Interceptor::new(
        "cms-social-publisher",
        policy.clone(),
        Some(SESSION.to_string()),
    );
    let (mut agent_writes, proxy_reads) = tokio::io::duplex(1 << 20);
    let (proxy_writes, agent_reads) = tokio::io::duplex(1 << 20);
    let arguments = [
        "cms-social".to_string(),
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
            json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "wordpress.posts.list",
                   "arguments": {"site": SITE, "status": "future", "per_page": 2}}}),
            json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "wordpress.posts.delete", "arguments": {"site": SITE, "post_id": 4127}}}),
            json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {"name": "wordpress.posts.publish",
                   "arguments": {"site": SITE, "title": "Q4 launch recap", "content": "<p>What shipped.</p>"}}}),
            json!({"jsonrpc": "2.0", "id": 6, "method": "tools/call", "params": {"name": "wordpress.posts.create_draft",
                   "arguments": {"site": SITE, "title": "Q4 launch recap", "content": "<p>What shipped.</p>"}}}),
            json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {"name": "x.posts.list",
                   "arguments": {"user_id": "2244994945", "max_results": 5}}}),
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
    log.note(&format!("The providers saw: {:#?}", providers.requests()));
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
    let mut expected: Vec<&str> = policy.read_only_tool_names().collect();
    expected.extend(policy.write_gated_tools.iter().map(|rule| rule.tool.as_str()));
    assert_eq!(listed, expected);

    // The scheduled-queue read: held as a publication.approve proposal under
    // the WordPress.com reads' inbox, not run.
    assert_eq!(replies[2]["result"]["isError"], false, "{}", replies[2]);
    let held_read = &replies[2]["result"]["structuredContent"];
    assert_eq!(held_read["status"], "proposal_queued", "{}", replies[2]);
    assert_eq!(held_read["approval_category"], "publication.approve");
    let read_artifact = held_read["artifact_path"].as_str().unwrap();
    assert!(
        read_artifact.starts_with("departments/marketing/inbox/wordpress/reads/"),
        "{read_artifact}"
    );
    assert!(
        workspace.path().join(read_artifact).is_file(),
        "the read's proposal artifact is in the workspace"
    );

    // The X read reached X with the session's X credential, unattended, and
    // came back normalised.
    assert_eq!(replies[6]["result"]["isError"], false, "{}", replies[6]);
    assert_eq!(
        replies[6]["result"]["structuredContent"]["records"][0]["likes"],
        120
    );

    // The forbidden deletion: refused by the gateway, never sent anywhere.
    assert_eq!(replies[3]["result"]["isError"], true, "{}", replies[3]);
    let refusal = replies[3]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(refusal.contains("forbidden"), "{refusal}");

    // The publication: held as a publication.approve proposal, its artifact
    // written in the session's workspace.
    let held = &replies[4]["result"]["structuredContent"];
    assert_eq!(replies[4]["result"]["isError"], false, "{}", replies[4]);
    assert_eq!(held["status"], "proposal_queued");
    assert_eq!(held["approval_category"], "publication.approve");
    let artifact_path = held["artifact_path"].as_str().unwrap();
    assert!(
        artifact_path.starts_with("departments/marketing/outbox/posts/"),
        "{artifact_path}"
    );
    assert!(
        workspace.path().join(artifact_path).is_file(),
        "the proposal artifact is in the workspace"
    );
    // The server's record: the publication under publication.approve, with
    // no amount, pending.
    let listed = sink.client.list_proposals(Some("marketing"), Some("pending")).await.unwrap();
    assert_eq!(listed.proposals.len(), 2, "{:#?}", listed.proposals);
    let read = listed
        .proposals
        .iter()
        .find(|proposal| proposal.tool == "wordpress.posts.list")
        .expect("the held read");
    assert_eq!(read.id, held_read["proposal_id"].as_str().unwrap());
    assert_eq!(read.approval_category, "publication.approve");
    assert_eq!(read.amount_usd, None);
    assert_eq!(read.session_id.as_deref(), Some(SESSION));
    assert_eq!(read.arguments["status"], "future");
    let proposal = listed
        .proposals
        .iter()
        .find(|proposal| proposal.tool == "wordpress.posts.publish")
        .expect("the held publication");
    assert_eq!(proposal.id, held["proposal_id"].as_str().unwrap());
    assert_eq!(proposal.tool, "wordpress.posts.publish");
    assert_eq!(proposal.extension, "cms-social-publisher");
    assert_eq!(proposal.department, "marketing");
    assert_eq!(proposal.approval_category, "publication.approve");
    assert_eq!(proposal.amount_usd, None);
    assert_eq!(proposal.routing.category, "publication.approve");
    assert_eq!(proposal.session_id.as_deref(), Some(SESSION));
    assert_eq!(proposal.arguments["title"], "Q4 launch recap");

    // The staging draft: no tier names it (operator decision P is open), so
    // the gateway refuses it as unclassified; no proposal, nothing sent.
    assert_eq!(replies[5]["result"]["isError"], true, "{}", replies[5]);
    let unlisted = replies[5]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(unlisted.contains("does not classify it"), "{unlisted}");
    assert!(!listed.proposals.iter().any(|p| p.tool == "wordpress.posts.create_draft"));

    // Only the X read reached a provider, with the placeholder credential;
    // nothing reached WordPress.com, not even a tunnel.
    let requests = providers.requests();
    assert_eq!(requests.len(), 1, "{requests:#?}");
    assert_eq!(
        requests[0].path,
        "/2/users/2244994945/tweets?max_results=5&tweet.fields=created_at%2Cpublic_metrics"
    );
    assert_eq!(requests[0].tunnel.as_deref(), Some("api.x.com:443"));
    assert_eq!(
        requests[0].header("authorization"),
        Some(format!("Bearer {X_TOKEN}").as_str())
    );
    assert!(
        providers.connects().iter().all(|connect| !connect.contains("wordpress")),
        "{:?}",
        providers.connects()
    );

    harness.shutdown();
}
