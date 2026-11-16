// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The legal connector's DocuSign read in process (milestone M6): the
//! DocuSign envelope listing, which no production build can reach yet (the
//! per-tenant host template is pending approval), so it is shown here over a
//! client the test constructs. The connector has no write function: every
//! write the catalog lists for it (drafts from an approved template and
//! sends) has the two-category column "`legal.approve` /
//! `publication.approve`", which is operator decision O.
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
/// base override) reaches it for the read, lists no write tool in either
/// mode, and runs none of the decision-O tools received as a call.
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
        assert_eq!(listed, docusign_pandadoc::READ_TOOLS, "{mode:?}");
        for tool in docusign_pandadoc::BLOCKED_ON_DECISION_O {
            let write = handler
                .call_tool(ToolCall {
                    name: (*tool).into(),
                    arguments: args(json!({"account_id": ACCOUNT})),
                })
                .await;
            note(&mut log, tool, &write, &server);
            assert!(
                matches!(write, Err(ToolError::Failed { .. })),
                "{tool} must not run: {write:?}"
            );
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
        .call_tool(ToolCall {
            name: "docusign.envelopes.list".into(),
            arguments: args(json!({"account_id": ACCOUNT, "from_date": "2026-11-01", "status": "completed", "count": 2})),
        })
        .await;
    note(&mut log, "read", &read, &server);
    assert_eq!(read.expect("read").structured["count"], 2);
    assert_eq!(server.requests().len(), 1);
}
