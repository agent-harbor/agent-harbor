// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The legal connector's DocuSign read in process (milestone M6): the
//! DocuSign envelope listing, which no production build can reach yet (the
//! per-tenant host template is pending approval), so it is shown here over a
//! client the test constructs. The DocuSign write tools (a draft envelope
//! from a template and a send) have no write function yet: their slice of
//! M6's write tools (S3) is not built. The PandaDoc writes (S2) are driven
//! through the binary by `legal_write_functions.rs`.
//!
//! What is a stand-in, and why: **the DocuSign API is the framework's
//! fixture-replay server** (`ReplayServer`), reached through the test-only
//! API base override. No production build has a DocuSign API base, and what
//! must be shown is the exact request the listing sends (path, query,
//! credential) and how the answer is paged, which only a recorder at the
//! receiving end with a known answer can show. The answer is hand-authored
//! from DocuSign's public API reference (`tests/fixtures/legal/docusign.json`,
//! citing its page). The functions, the HTTP client and the sockets are real.

mod common;

use ah_mcp_connector::connectors::{BearerCredential, JsonApi, docusign_pandadoc};
use ah_mcp_connector::test_support::ReplayServer;
use ah_mcp_connector::{
    AccessMode, ApiBase, ConnectorHandler, HttpClientConfig, SaasHttpClient, ToolCall, ToolError,
    ToolOutput,
};
use common::{TestLog, legal_fixtures};
use serde_json::{Map, Value, json};

const SUITE: &str = "legal_docusign_in_process";
const ACCOUNT: &str = "8f1c2d3e-4a5b-4c6d-8e7f-9a0b1c2d3e4f";

fn api(server: &ReplayServer, provider: &'static str, var: &'static str) -> JsonApi {
    let client = SaasHttpClient::new(
        ApiBase::test_override(server.base_url()),
        &HttpClientConfig::default(),
    )
    .expect("a client");
    JsonApi::new(
        provider,
        client,
        BearerCredential::new(var, Some(format!("token-for-{provider}"))),
    )
}

fn args(value: Value) -> Map<String, Value> {
    value.as_object().expect("arguments are an object").clone()
}

fn note(
    log: &mut TestLog,
    label: &str,
    result: &Result<ToolOutput, ToolError>,
    server: &ReplayServer,
) {
    log.note(&format!(
        "{label}: {result:#?}\nrequests: {:#?}",
        server.requests()
    ));
}

#[tokio::test]
async fn docusign_lists_envelopes_by_the_documented_query_and_pages_by_position() {
    let mut log = TestLog::new(SUITE, "docusign");
    let server = ReplayServer::start(legal_fixtures("docusign.json")).await.unwrap();
    let api = api(
        &server,
        "DocuSign",
        docusign_pandadoc::DOCUSIGN_CREDENTIAL_ENV,
    );

    let listed = docusign_pandadoc::list_envelopes(
        &api,
        &args(json!({"account_id": ACCOUNT, "from_date": "2026-11-01", "status": "completed", "count": 2})),
    )
    .await;
    note(&mut log, "list", &listed, &server);
    let listed = listed.expect("the envelopes are listed");
    assert_eq!(
        listed.structured["records"][0],
        json!({"source": "docusign", "kind": "envelope", "source_id": "e-1", "subject": "Please sign: Acme MSA",
               "status": "completed", "created_at": "2026-11-02T09:00:00.0000000Z", "sent_at": "2026-11-02T09:05:00.0000000Z",
               "completed_at": "2026-11-04T15:00:00.0000000Z", "status_changed_at": "2026-11-04T15:00:00.0000000Z"})
    );
    assert_eq!(listed.structured["records"][1]["sent_at"], Value::Null);
    assert_eq!(
        listed.structured["page"],
        json!({"has_more": true, "next_start_position": 2})
    );
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "GET");
    assert_eq!(
        requests[0].path,
        format!(
            "/restapi/v2.1/accounts/{ACCOUNT}/envelopes?from_date=2026-11-01&count=2&start_position=0&status=completed"
        )
    );
    assert_eq!(
        requests[0].header("authorization"),
        Some("Bearer token-for-DocuSign")
    );

    for (label, bad) in [
        ("no from_date", json!({"account_id": ACCOUNT})),
        (
            "bad account",
            json!({"account_id": "a/b", "from_date": "2026-11-01"}),
        ),
        (
            "unknown status",
            json!({"account_id": ACCOUNT, "from_date": "2026-11-01", "status": "purged"}),
        ),
    ] {
        let result = docusign_pandadoc::list_envelopes(&api, &args(bad)).await;
        note(&mut log, label, &result, &server);
        assert!(
            matches!(result, Err(ToolError::InvalidArguments(_))),
            "{label}: {result:?}"
        );
    }
    assert_eq!(server.requests().len(), 1, "no refusal sent anything");
}

/// The handler given a DocuSign client (only possible through the test
/// base override) reaches it for the read, lists no DocuSign write tool in
/// either mode (`write-gated` adds only the PandaDoc writes of M6 S2), and
/// runs none of the DocuSign write tools, whose slice (M6 S3) is not built,
/// received as a call. A PandaDoc write received as a plain call, not an
/// approved execution, is the not-executed tool error and sends nothing.
#[tokio::test]
async fn the_handler_with_a_docusign_client_reads_but_has_no_write_tool() {
    let mut log = TestLog::new(SUITE, "handler");
    let server = ReplayServer::start(legal_fixtures("docusign.json")).await.unwrap();
    for mode in [AccessMode::ReadOnly, AccessMode::WriteGated] {
        let handler = docusign_pandadoc::DocusignPandadocConnector::new(
            mode,
            api(
                &server,
                "PandaDoc",
                docusign_pandadoc::PANDADOC_CREDENTIAL_ENV,
            ),
            Some(api(
                &server,
                "DocuSign",
                docusign_pandadoc::DOCUSIGN_CREDENTIAL_ENV,
            )),
        );
        let listed: Vec<String> = handler.tools().into_iter().map(|tool| tool.name).collect();
        let mut expected = docusign_pandadoc::READ_TOOLS.to_vec();
        if mode == AccessMode::WriteGated {
            expected.extend(docusign_pandadoc::WRITE_TOOLS);
        }
        assert_eq!(listed, expected, "{mode:?}");
        for tool in docusign_pandadoc::BLOCKED_ON_DECISION_O {
            assert!(!listed.iter().any(|name| name == tool), "{tool}");
            let write = handler
                .call_tool(ToolCall::new(*tool, args(json!({"account_id": ACCOUNT}))))
                .await;
            note(&mut log, tool, &write, &server);
            assert!(
                matches!(write, Err(ToolError::Failed { .. })),
                "{tool} must not run: {write:?}"
            );
        }
        if mode == AccessMode::WriteGated {
            for tool in docusign_pandadoc::WRITE_TOOLS {
                let write = handler
                    .call_tool(ToolCall::new(
                        *tool,
                        args(json!({"document_id": "msFYActMfJHqNTKH8YSvF1"})),
                    ))
                    .await;
                note(&mut log, tool, &write, &server);
                assert!(
                    matches!(&write, Err(ToolError::Failed { details: Some(details), .. })
                        if details["executed"] == false),
                    "{tool} runs only as an approved execution: {write:?}"
                );
            }
        }
    }
    assert!(server.requests().is_empty(), "no write call sent anything");
    let handler = docusign_pandadoc::DocusignPandadocConnector::new(
        AccessMode::WriteGated,
        api(
            &server,
            "PandaDoc",
            docusign_pandadoc::PANDADOC_CREDENTIAL_ENV,
        ),
        Some(api(
            &server,
            "DocuSign",
            docusign_pandadoc::DOCUSIGN_CREDENTIAL_ENV,
        )),
    );
    let read = handler
        .call_tool(ToolCall::new(
            "docusign.envelopes.list",
            args(json!({"account_id": ACCOUNT, "from_date": "2026-11-01", "status": "completed", "count": 2})),
        ))
        .await;
    note(&mut log, "read", &read, &server);
    assert_eq!(read.expect("read").structured["count"], 2);
    assert_eq!(server.requests().len(), 1);
}
