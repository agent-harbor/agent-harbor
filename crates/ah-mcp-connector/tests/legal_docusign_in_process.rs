// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The legal connector's DocuSign tools in process (milestone M6): the
//! DocuSign envelope listing and, since slice S3a of M6's write tools, the
//! two DocuSign write functions (`create_draft_envelope`, a draft envelope
//! from a template, and `send_envelope`, its send;
//! `specs/Department-SaaS-Connectors.md` § Legal and knowledge connector
//! handlers, "Write tools"). No production build can reach DocuSign yet (the
//! per-tenant host template is pending approval), so the requests are shown
//! here over a client the test constructs, and the production build is shown
//! to send nothing. The PandaDoc writes (S2) are driven through the binary by
//! `legal_write_functions.rs`.
//!
//! What is a stand-in, and why:
//!
//! - **The DocuSign API is the framework's fixture-replay server**
//!   (`ReplayServer`), reached through the test-only API base override. No
//!   production build has a DocuSign API base, and what must be shown is the
//!   exact request each function sends (method, path, query, credential,
//!   body), that the send reads the envelope before it writes, and that a
//!   refused call sends nothing, which only a recorder at the receiving end
//!   with known answers can show. The answers are hand-authored from
//!   DocuSign's public API reference (`tests/fixtures/legal/docusign.json`
//!   and `docusign-writes.json`, each entry citing its page and marked
//!   `hand_authored`), not captured traffic. The functions, the handler, the
//!   HTTP client and the sockets are real.
//! - **The production build's part runs the built binary** behind the
//!   `InterceptingProxy` of the other legal suites, which records every
//!   tunnel it is asked for; it has no fixture, because the claim is that
//!   nothing is asked for. The credential is a broker placeholder
//!   (`ah_broker_ref:…`), the value an executor holds.

mod common;

use ah_mcp_connector::connectors::{BearerCredential, JsonApi, docusign_pandadoc};
use ah_mcp_connector::test_support::{FixtureSet, RecordedRequest, ReplayServer};
use ah_mcp_connector::{
    AccessMode, ApiBase, ConnectorHandler, HttpClientConfig, SaasHttpClient, ToolCall, ToolError,
    ToolOutput,
};
use common::{Session, TestLog, legal_fixtures};
use serde_json::{Map, Value, json};

const SUITE: &str = "legal_docusign_in_process";
const ACCOUNT: &str = "8f1c2d3e-4a5b-4c6d-8e7f-9a0b1c2d3e4f";

/// The proposal id an approved call executes under.
const KEY: &str = "prop_01JE6D0C5GN000000000000001";

/// A DocuSign credential (`docusign-write-oauth`, scope `signature`) as a
/// broker would hand it over. The manifest does not declare it until M6 S3b,
/// so no executor holds it yet; the functions are given it directly here.
const DOCUSIGN_WRITE_TOKEN: &str = "ah_broker_ref:docusign:docusign-write-oauth";

const TEMPLATE: &str = "b7c1d2e3-f4a5-4b6c-8d7e-9f0a1b2c3d4e";
/// The envelope `create_draft_envelope` creates from the full arguments, and
/// from the minimal ones.
const NEW_ENVELOPE: &str = "4f6e8d0c-2b1a-4c3d-9e8f-7a6b5c4d3e2f";
const NEW_MINIMAL_ENVELOPE: &str = "5a7b9c1d-3e5f-4a6b-8c7d-9e0f1a2b3c4d";
/// A draft envelope (`created`), the one status DocuSign sends from.
const DRAFT: &str = "93be49ab-afa0-4adf-933c-f752070d71ec";
/// An envelope already sent: what a send repeated after a lost answer finds.
const SENT: &str = "a1b2c3d4-e5f6-4a7b-8c9d-0e1f2a3b4c5d";
const COMPLETED: &str = "c3d4e5f6-a7b8-4c9d-8e0f-1a2b3c4d5e6f";
/// A draft DocuSign refuses to send (no documents).
const INCOMPLETE: &str = "d4e5f6a7-b8c9-4d0e-8f1a-2b3c4d5e6f7a";
const MISSING: &str = "e5f6a7b8-c9d0-4e1f-8a2b-3c4d5e6f7a8b";
/// An envelope whose read answers no `status` (the fixture would answer a
/// `PUT` of it): not known to be a draft, so never sent.
const NO_STATUS: &str = "f6a7b8c9-d0e1-4f2a-8b3c-4d5e6f7a8b9c";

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
/// base override) lists the read tools in `read-only` mode and the read
/// tools then the write tools (the two PandaDoc writes of M6 S2, then the
/// two DocuSign writes of M6 S3a) in `write-gated` mode; it serves the read
/// with the client; and in either mode a call of any write tool that is not
/// an approved execution is the not-executed tool error and sends nothing,
/// even with a DocuSign client and a fixture ready to answer.
///
/// (Changed with M6 S3a: until then the handler listed and ran neither
/// DocuSign write, a call of one being a plain tool error; the test was
/// `the_handler_with_a_docusign_client_reads_but_has_no_write_tool`.)
#[tokio::test]
async fn the_handler_with_a_docusign_client_reads_and_runs_writes_only_as_approved_executions() {
    let mut log = TestLog::new(SUITE, "handler");
    let mut fixtures = legal_fixtures("docusign.json");
    fixtures.0.extend(legal_fixtures("docusign-writes.json").0);
    let server = ReplayServer::start(fixtures).await.unwrap();
    assert_eq!(
        docusign_pandadoc::WRITE_TOOLS,
        [
            "pandadoc.documents.create_from_template",
            "pandadoc.documents.send",
            "docusign.envelopes.create_draft",
            "docusign.envelopes.send",
        ]
    );
    for mode in [AccessMode::ReadOnly, AccessMode::WriteGated] {
        let handler = handler(&server, mode);
        let listed: Vec<String> = handler.tools().into_iter().map(|tool| tool.name).collect();
        let mut expected = docusign_pandadoc::READ_TOOLS.to_vec();
        if mode == AccessMode::WriteGated {
            expected.extend(docusign_pandadoc::WRITE_TOOLS);
        }
        assert_eq!(listed, expected, "{mode:?}");
        for tool in docusign_pandadoc::WRITE_TOOLS {
            let write = handler.call_tool(ToolCall::new(*tool, valid_arguments(tool))).await;
            note(&mut log, tool, &write, &server);
            assert!(
                matches!(&write, Err(ToolError::Failed { details: Some(details), .. })
                    if details["executed"] == false),
                "{tool} runs only as an approved execution ({mode:?}): {write:?}"
            );
        }
    }
    assert!(server.requests().is_empty(), "no write call sent anything");
    let read = handler(&server, AccessMode::WriteGated)
        .call_tool(ToolCall::new(
            "docusign.envelopes.list",
            args(json!({"account_id": ACCOUNT, "from_date": "2026-11-01", "status": "completed", "count": 2})),
        ))
        .await;
    note(&mut log, "read", &read, &server);
    assert_eq!(read.expect("read").structured["count"], 2);
    assert_eq!(server.requests().len(), 1);
}

/// A `docusign-pandadoc` handler over `server` for both providers, the
/// DocuSign client holding the executor's credential.
fn handler(
    server: &ReplayServer,
    mode: AccessMode,
) -> docusign_pandadoc::DocusignPandadocConnector {
    docusign_pandadoc::DocusignPandadocConnector::new(
        mode,
        api(
            server,
            "PandaDoc",
            docusign_pandadoc::PANDADOC_CREDENTIAL_ENV,
        ),
        Some(docusign_api(server)),
    )
}

/// The DocuSign API over `server` with the executor's `docusign-write-oauth`.
fn docusign_api(server: &ReplayServer) -> JsonApi {
    let client = SaasHttpClient::new(
        ApiBase::test_override(server.base_url()),
        &HttpClientConfig::default(),
    )
    .expect("a client");
    docusign_pandadoc::docusign_api(
        client,
        BearerCredential::new(
            docusign_pandadoc::DOCUSIGN_CREDENTIAL_ENV,
            Some(DOCUSIGN_WRITE_TOKEN.to_string()),
        ),
    )
}

/// Valid arguments of each write tool.
fn valid_arguments(tool: &str) -> Map<String, Value> {
    args(match tool {
        "pandadoc.documents.create_from_template" => {
            json!({"template_id": "hryJY9mqYZHjQCYQuSjRQg",
            "name": "Globex NDA", "recipients": [{"email": "bill@globex.example", "role": "Client"}]})
        }
        "pandadoc.documents.send" => json!({"document_id": "msFYActMfJHqNTKH8YSvF1"}),
        "docusign.envelopes.create_draft" => draft_arguments(),
        "docusign.envelopes.send" => json!({"account_id": ACCOUNT, "envelope_id": DRAFT}),
        other => panic!("no arguments for {other}"),
    })
}

/// A draft from the template with every optional field: two roles and an
/// email message.
fn draft_arguments() -> Value {
    json!({
        "account_id": ACCOUNT,
        "template_id": TEMPLATE,
        "email_subject": "Please sign: Initech NDA",
        "email_blurb": "Hello Peter,\nthe NDA is ready for your signature.",
        "template_roles": [
            {"role_name": "Client", "name": "Peter Gibbons", "email": "peter@initech.example"},
            {"role_name": "Vendor", "name": "Dana Lee", "email": "legal@agent-harbor.example"},
        ],
    })
}

/// A call of `tool` that is the approved execution of proposal [`KEY`].
fn approved(tool: &str, arguments: Value) -> ToolCall {
    let mut call = ToolCall::new(tool, args(arguments));
    call.approved_execution = Some(KEY.to_string());
    call
}

/// Check one request DocuSign received: its method and path, the executor's
/// bearer credential, JSON on both sides and no idempotency key (DocuSign
/// takes none). Returns its body (`null` when it has none).
fn the_docusign_request(request: &RecordedRequest, method: &str, path: &str) -> Value {
    assert_eq!(
        (request.method.as_str(), request.path.as_str()),
        (method, path),
        "{request:#?}"
    );
    assert_eq!(
        request.header("authorization"),
        Some(format!("Bearer {DOCUSIGN_WRITE_TOKEN}").as_str())
    );
    assert_eq!(request.header("accept"), Some("application/json"));
    for (name, _) in &request.headers {
        assert!(
            !name.contains("idempotency"),
            "no idempotency key is sent: {name}"
        );
    }
    if method == "GET" {
        assert!(request.body.is_empty(), "a read has no body: {request:#?}");
        return Value::Null;
    }
    assert_eq!(request.header("content-type"), Some("application/json"));
    serde_json::from_slice(&request.body).expect("a JSON body")
}

fn envelopes() -> String {
    format!("/restapi/v2.1/accounts/{ACCOUNT}/envelopes")
}

/// The DocuSign write functions (§ Legal and knowledge connector handlers,
/// "Write tools"), in process against the fixture-replay server, run as the
/// handler runs them for an approved execution:
///
/// - `docusign.envelopes.create_draft` sends exactly one `POST
///   /restapi/v2.1/accounts/{account_id}/envelopes` whose body is
///   `templateId`, `templateRoles` (`roleName`, `name`, `email`),
///   `emailSubject`, `emailBlurb` only when given, and the constant `status:
///   created`, and nothing else (no `transactionId`, documents or recipients
///   beyond the roles); its record is `{source, kind, source_id, status,
///   status_changed_at}`; DocuSign's refusal is a tool error with its status
///   and body;
/// - `docusign.envelopes.send` reads the envelope (`GET …/envelopes/{id}`)
///   and, only when its status is `created`, sends `PUT …/envelopes/{id}`
///   with exactly `{"status": "sent"}`; an envelope in any other status (one
///   already sent, as a repeated send finds it, and one completed) is a tool
///   error naming that status after the read alone; a read DocuSign refuses
///   (`404`) is its provider error with no `PUT`; a `PUT` DocuSign refuses is
///   its provider error; the record's status is `sent`.
///
/// Each request carries the executor's credential and no idempotency key;
/// each result carries the proposal id with `provider_deduplicates: false`.
/// Malformed arguments, and a key that is not a proposal id, are `-32602`
/// (`InvalidArguments`) and send nothing; the bounds themselves are
/// accepted.
///
/// No other credential reaches DocuSign: over a DocuSign client whose
/// variable is unset, as the executor leaves it until M6 S3b declares
/// `docusign-write-oauth`, an approved DocuSign write is the tool error
/// naming `DOCUSIGN_ACCESS_TOKEN` and sends nothing, although the PandaDoc
/// client holds a token.
///
/// Then the production build: the built binary, which has no DocuSign
/// client, started with the executor's environment as declared (only
/// `pandadoc-write-oauth`), answers an approved call of either write with the
/// tool error that nothing was sent (not `-32602`: the arguments are valid),
/// checks the arguments first (`-32602`), and opens no tunnel.
#[tokio::test]
async fn docusign_write_functions_send_the_documented_requests_and_the_production_build_sends_nothing()
 {
    let mut log = TestLog::new(SUITE, "writes");
    let server = ReplayServer::start(legal_fixtures("docusign-writes.json")).await.unwrap();
    let handler = handler(&server, AccessMode::WriteGated);
    let create = "docusign.envelopes.create_draft";
    let send = "docusign.envelopes.send";
    let idempotency = json!({"key": KEY, "provider_deduplicates": false});

    // create_draft, with every optional field.
    let sent_before = server.requests().len();
    let created = handler.call_tool(approved(create, draft_arguments())).await;
    note(&mut log, "create", &created, &server);
    let created = created.expect("the draft is created");
    let requests = &server.requests()[sent_before..];
    assert_eq!(requests.len(), 1, "{requests:#?}");
    let body = the_docusign_request(&requests[0], "POST", &envelopes());
    assert_eq!(
        body,
        json!({
            "templateId": TEMPLATE,
            "templateRoles": [
                {"roleName": "Client", "name": "Peter Gibbons", "email": "peter@initech.example"},
                {"roleName": "Vendor", "name": "Dana Lee", "email": "legal@agent-harbor.example"},
            ],
            "emailSubject": "Please sign: Initech NDA",
            "emailBlurb": "Hello Peter,\nthe NDA is ready for your signature.",
            "status": "created",
        })
    );
    let output = &created.structured;
    assert_eq!(output["connector"], "docusign-pandadoc");
    assert_eq!(output["kind"], "envelope");
    assert_eq!(
        output["record"],
        json!({"source": "docusign", "kind": "envelope", "source_id": NEW_ENVELOPE,
               "status": "created", "status_changed_at": "2026-12-02T10:00:00.0000000Z"})
    );
    assert_eq!(output["raw"]["uri"], format!("/envelopes/{NEW_ENVELOPE}"));
    assert_eq!(output["idempotency"], idempotency);

    // create_draft with only the required fields: no `emailBlurb`.
    let sent_before = server.requests().len();
    let minimal = json!({"account_id": ACCOUNT, "template_id": TEMPLATE,
        "email_subject": "Please sign: Globex NDA",
        "template_roles": [{"role_name": "Client", "name": "Bill Lumbergh", "email": "bill@globex.example"}]});
    let created =
        docusign_pandadoc::create_draft_envelope(&docusign_api(&server), &args(minimal), KEY).await;
    note(&mut log, "create minimal", &created, &server);
    assert_eq!(
        created.expect("created").structured["record"]["source_id"],
        NEW_MINIMAL_ENVELOPE
    );
    let requests = &server.requests()[sent_before..];
    assert_eq!(requests.len(), 1, "{requests:#?}");
    assert_eq!(
        the_docusign_request(&requests[0], "POST", &envelopes()),
        json!({"templateId": TEMPLATE,
               "templateRoles": [{"roleName": "Client", "name": "Bill Lumbergh", "email": "bill@globex.example"}],
               "emailSubject": "Please sign: Globex NDA", "status": "created"})
    );

    // DocuSign refuses a template it does not know: its status and body.
    let sent_before = server.requests().len();
    let refused = handler
        .call_tool(approved(
            create,
            json!({"account_id": ACCOUNT, "template_id": "missing-template",
                   "email_subject": "Please sign: Globex NDA",
                   "template_roles": [{"role_name": "Client", "name": "Bill Lumbergh", "email": "bill@globex.example"}]}),
        ))
        .await;
    note(&mut log, "create refused", &refused, &server);
    assert!(
        matches!(&refused, Err(ToolError::Failed { details: Some(details), .. })
            if details["status"] == 400 && details["body"]["errorCode"] == "TEMPLATE_ID_INVALID"),
        "{refused:?}"
    );
    assert_eq!(server.requests().len(), sent_before + 1);

    // send: the read, then the `PUT` of `status: sent`.
    let sent_before = server.requests().len();
    let sent = handler
        .call_tool(approved(
            send,
            json!({"account_id": ACCOUNT, "envelope_id": DRAFT}),
        ))
        .await;
    note(&mut log, "send", &sent, &server);
    let sent = sent.expect("the draft is sent");
    let requests = &server.requests()[sent_before..];
    assert_eq!(requests.len(), 2, "the read, then the write: {requests:#?}");
    let path = format!("{}/{DRAFT}", envelopes());
    assert_eq!(
        the_docusign_request(&requests[0], "GET", &path),
        Value::Null
    );
    assert_eq!(
        the_docusign_request(&requests[1], "PUT", &path),
        json!({"status": "sent"})
    );
    let output = &sent.structured;
    assert_eq!(output["kind"], "envelope");
    assert_eq!(
        output["record"],
        json!({"source": "docusign", "kind": "envelope", "source_id": DRAFT,
               "status": "sent", "status_changed_at": null})
    );
    assert_eq!(output["raw"], json!({"envelopeId": DRAFT}));
    assert_eq!(output["idempotency"], idempotency);

    // An envelope not in `created`: a tool error naming its status, after the
    // read alone (the fixture would answer a `PUT` of the sent one).
    for (envelope, status) in [(SENT, "sent"), (COMPLETED, "completed")] {
        let sent_before = server.requests().len();
        let refused = handler
            .call_tool(approved(
                send,
                json!({"account_id": ACCOUNT, "envelope_id": envelope}),
            ))
            .await;
        note(&mut log, status, &refused, &server);
        match &refused {
            Err(ToolError::Failed { message, details }) => {
                assert!(message.contains(status), "{message}");
                assert!(message.contains("Nothing was written"), "{message}");
                let details = details.as_ref().expect("details");
                assert_eq!(details["envelope_status"], status);
                assert_ne!(details["executed"], false, "not the not-executed error");
            }
            other => panic!("{status}: {other:?}"),
        }
        let requests = &server.requests()[sent_before..];
        assert_eq!(requests.len(), 1, "only the read: {requests:#?}");
        the_docusign_request(&requests[0], "GET", &format!("{}/{envelope}", envelopes()));
    }

    // An envelope whose read names no status is not known to be a draft:
    // the same tool error, `unknown`, after the read alone (fail closed).
    let sent_before = server.requests().len();
    let refused = handler
        .call_tool(approved(
            send,
            json!({"account_id": ACCOUNT, "envelope_id": NO_STATUS}),
        ))
        .await;
    note(&mut log, "no status", &refused, &server);
    match &refused {
        Err(ToolError::Failed { message, details }) => {
            assert!(message.contains("`unknown`"), "{message}");
            assert!(message.contains("Nothing was written"), "{message}");
            let details = details.as_ref().expect("details");
            assert_eq!(details["envelope_status"], Value::Null);
            assert_eq!(details["envelope_id"], NO_STATUS);
        }
        other => panic!("no status: {other:?}"),
    }
    let requests = &server.requests()[sent_before..];
    assert_eq!(requests.len(), 1, "only the read: {requests:#?}");
    the_docusign_request(&requests[0], "GET", &format!("{}/{NO_STATUS}", envelopes()));

    // A read DocuSign refuses is its provider error, and nothing is written.
    let sent_before = server.requests().len();
    let refused = handler
        .call_tool(approved(
            send,
            json!({"account_id": ACCOUNT, "envelope_id": MISSING}),
        ))
        .await;
    note(&mut log, "send missing", &refused, &server);
    assert!(
        matches!(&refused, Err(ToolError::Failed { details: Some(details), .. })
            if details["status"] == 404 && details["body"]["errorCode"] == "ENVELOPE_DOES_NOT_EXIST"),
        "{refused:?}"
    );
    let requests = &server.requests()[sent_before..];
    assert_eq!(requests.len(), 1, "only the read: {requests:#?}");
    assert_eq!(requests[0].method, "GET");

    // A send DocuSign refuses is its provider error.
    let sent_before = server.requests().len();
    let refused = handler
        .call_tool(approved(
            send,
            json!({"account_id": ACCOUNT, "envelope_id": INCOMPLETE}),
        ))
        .await;
    note(&mut log, "send incomplete", &refused, &server);
    assert!(
        matches!(&refused, Err(ToolError::Failed { details: Some(details), .. })
            if details["status"] == 400 && details["body"]["errorCode"] == "ENVELOPE_IS_INCOMPLETE"),
        "{refused:?}"
    );
    let requests = &server.requests()[sent_before..];
    assert_eq!(
        requests.iter().map(|r| r.method.as_str()).collect::<Vec<_>>(),
        ["GET", "PUT"]
    );

    // Malformed arguments: `InvalidArguments` (-32602), nothing sent.
    let with = |key: &str, value: Value| {
        let mut arguments = draft_arguments();
        arguments[key] = value;
        arguments
    };
    let with_role = |role: Value| with("template_roles", json!([role]));
    let roles = |n: usize| {
        Value::Array(
            (0..n)
                .map(|i| {
                    json!({"role_name": format!("Role {i}"), "name": format!("Signer {i}"),
                                "email": format!("signer{i}@initech.example")})
                })
                .collect(),
        )
    };
    let mut malformed: Vec<(&str, Value)> = vec![
        // Ids: missing, not a path segment, too long, not a string.
        (create, {
            let mut arguments = draft_arguments();
            arguments.as_object_mut().unwrap().remove("account_id");
            arguments
        }),
        (create, with("account_id", json!("../accounts"))),
        (create, with("account_id", json!("a".repeat(256)))),
        (create, {
            let mut arguments = draft_arguments();
            arguments.as_object_mut().unwrap().remove("template_id");
            arguments
        }),
        (create, with("template_id", json!("tmpl nda"))),
        (create, with("template_id", json!(7))),
        // `email_subject`: missing, empty, blank, over 100 characters, a
        // control character, not a string.
        (create, {
            let mut arguments = draft_arguments();
            arguments.as_object_mut().unwrap().remove("email_subject");
            arguments
        }),
        (create, with("email_subject", json!(""))),
        (create, with("email_subject", json!("   "))),
        (create, with("email_subject", json!("s".repeat(101)))),
        (create, with("email_subject", json!("a\u{7}b"))),
        (create, with("email_subject", json!(["Please sign"]))),
        // `email_blurb`: empty, blank, over 10000 characters.
        (create, with("email_blurb", json!(""))),
        (create, with("email_blurb", json!(" \n "))),
        (create, with("email_blurb", json!("b".repeat(10_001)))),
        // `template_roles`: missing, not an array, empty, over 50, an entry
        // not an object; a role missing or with a blank, overlong or
        // repeated role name, a missing, blank or overlong name, a missing
        // or not plain address, a field the tool never sends.
        (create, {
            let mut arguments = draft_arguments();
            arguments.as_object_mut().unwrap().remove("template_roles");
            arguments
        }),
        (
            create,
            with("template_roles", json!({"role_name": "Client"})),
        ),
        (create, with("template_roles", json!([]))),
        (create, with("template_roles", roles(51))),
        (create, with("template_roles", json!(["Client"]))),
        (
            create,
            with_role(json!({"name": "Peter Gibbons", "email": "peter@initech.example"})),
        ),
        (
            create,
            with_role(
                json!({"role_name": " ", "name": "Peter Gibbons", "email": "peter@initech.example"}),
            ),
        ),
        (
            create,
            with_role(
                json!({"role_name": "r".repeat(101), "name": "Peter Gibbons", "email": "peter@initech.example"}),
            ),
        ),
        (
            create,
            with(
                "template_roles",
                json!([
                    {"role_name": "Client", "name": "Peter Gibbons", "email": "peter@initech.example"},
                    {"role_name": "Client", "name": "Dana Lee", "email": "legal@agent-harbor.example"},
                ]),
            ),
        ),
        (
            create,
            with_role(json!({"role_name": "Client", "email": "peter@initech.example"})),
        ),
        (
            create,
            with_role(json!({"role_name": "Client", "name": "", "email": "peter@initech.example"})),
        ),
        (
            create,
            with_role(
                json!({"role_name": "Client", "name": "é".repeat(101), "email": "peter@initech.example"}),
            ),
        ),
        (
            create,
            with_role(json!({"role_name": "Client", "name": "Peter Gibbons"})),
        ),
        (
            create,
            with_role(
                json!({"role_name": "Client", "name": "Peter Gibbons", "email": "Peter <peter@initech.example>"}),
            ),
        ),
        (
            create,
            with_role(
                json!({"role_name": "Client", "name": "Peter Gibbons", "email": "peter@localhost"}),
            ),
        ),
        (
            create,
            with_role(
                json!({"role_name": "Client", "name": "Peter Gibbons", "email": "peter@initech.example", "routingOrder": "1"}),
            ),
        ),
        (
            create,
            with_role(
                json!({"role_name": "Client", "name": "Peter Gibbons", "email": "peter@initech.example", "clientUserId": "1"}),
            ),
        ),
        // send: missing or bad ids, and every field the tool never sends.
        (send, json!({"account_id": ACCOUNT})),
        (send, json!({"envelope_id": DRAFT})),
        (
            send,
            json!({"account_id": ACCOUNT, "envelope_id": "../envelopes"}),
        ),
        (send, json!({"account_id": "a/b", "envelope_id": DRAFT})),
        (
            send,
            json!({"account_id": ACCOUNT, "envelope_id": DRAFT, "status": "sent"}),
        ),
        (
            send,
            json!({"account_id": ACCOUNT, "envelope_id": DRAFT, "resend_envelope": true}),
        ),
    ];
    // Unknown keys of the draft: the envelope fields the tool never sends,
    // and DocuSign's own spelling of the fields it does.
    for key in [
        "status",
        "transactionId",
        "transaction_id",
        "documents",
        "recipients",
        "notification",
        "templateId",
        "templateRoles",
        "emailSubject",
        "emailBlurb",
    ] {
        malformed.push((create, with(key, json!("created"))));
    }
    let sent_before = server.requests().len();
    for (tool, arguments) in &malformed {
        let result = handler.call_tool(approved(tool, arguments.clone())).await;
        assert!(
            matches!(result, Err(ToolError::InvalidArguments(_))),
            "{tool} {arguments}: {result:?}"
        );
    }
    // A key that is not a proposal id: refused before anything is sent.
    for (tool, key) in [(create, ""), (send, "prop with spaces")] {
        let result = if tool == create {
            docusign_pandadoc::create_draft_envelope(
                &docusign_api(&server),
                &args(draft_arguments()),
                key,
            )
            .await
        } else {
            docusign_pandadoc::send_envelope(
                &docusign_api(&server),
                &args(json!({"account_id": ACCOUNT, "envelope_id": DRAFT})),
                key,
            )
            .await
        };
        assert!(
            matches!(result, Err(ToolError::InvalidArguments(_))),
            "{tool}: {result:?}"
        );
    }
    log.note(&format!("{} malformed calls refused", malformed.len() + 2));
    assert_eq!(
        server.requests().len(),
        sent_before,
        "no malformed call sent anything"
    );

    // The bounds themselves are accepted and reach DocuSign (which has no
    // fixture for them and answers 404, a provider error), sent as given.
    let mut at_most = roles(49).as_array().unwrap().clone();
    at_most.push(json!({"role_name": "r".repeat(100), "name": "é".repeat(100), "email": "last@initech.example"}));
    let bounds = json!({"account_id": "a".repeat(255), "template_id": "t".repeat(255),
        "email_subject": "s".repeat(100), "email_blurb": "b".repeat(10_000), "template_roles": at_most});
    let sent_before = server.requests().len();
    let result = handler.call_tool(approved(create, bounds.clone())).await;
    assert!(
        matches!(&result, Err(ToolError::Failed { details: Some(details), .. }) if details["status"] == 404),
        "{result:?}"
    );
    let requests = &server.requests()[sent_before..];
    assert_eq!(requests.len(), 1);
    let body = the_docusign_request(
        &requests[0],
        "POST",
        &format!("/restapi/v2.1/accounts/{}/envelopes", "a".repeat(255)),
    );
    assert_eq!(body["templateId"], bounds["template_id"]);
    assert_eq!(body["emailSubject"], bounds["email_subject"]);
    assert_eq!(body["emailBlurb"], bounds["email_blurb"]);
    assert_eq!(body["templateRoles"].as_array().unwrap().len(), 50);
    assert_eq!(
        body["templateRoles"][49],
        json!({"roleName": "r".repeat(100), "name": "é".repeat(100), "email": "last@initech.example"})
    );
    let sent_before = server.requests().len();
    let result = handler
        .call_tool(approved(
            send,
            json!({"account_id": "a".repeat(255), "envelope_id": "e".repeat(255)}),
        ))
        .await;
    assert!(
        matches!(&result, Err(ToolError::Failed { details: Some(details), .. }) if details["status"] == 404),
        "{result:?}"
    );
    let requests = &server.requests()[sent_before..];
    assert_eq!(requests.len(), 1, "the read, refused: no write");
    the_docusign_request(
        &requests[0],
        "GET",
        &format!(
            "/restapi/v2.1/accounts/{}/envelopes/{}",
            "a".repeat(255),
            "e".repeat(255)
        ),
    );

    // No fallback to PandaDoc's credential: over a DocuSign client whose
    // variable is unset (the executor binds no DocuSign credential until
    // S3b) and a PandaDoc client holding a token, an approved DocuSign write
    // is the tool error naming `DOCUSIGN_ACCESS_TOKEN`, and nothing is sent
    // (the fixture would answer the draft).
    let client = SaasHttpClient::new(
        ApiBase::test_override(server.base_url()),
        &HttpClientConfig::default(),
    )
    .expect("a client");
    let unset = docusign_pandadoc::DocusignPandadocConnector::new(
        AccessMode::WriteGated,
        api(
            &server,
            "PandaDoc",
            docusign_pandadoc::PANDADOC_CREDENTIAL_ENV,
        ),
        Some(docusign_pandadoc::docusign_api(
            client,
            BearerCredential::new(docusign_pandadoc::DOCUSIGN_CREDENTIAL_ENV, None),
        )),
    );
    let sent_before = server.requests().len();
    for (tool, arguments) in [
        (create, draft_arguments()),
        (send, json!({"account_id": ACCOUNT, "envelope_id": DRAFT})),
    ] {
        let result = unset.call_tool(approved(tool, arguments)).await;
        note(&mut log, "unset credential", &result, &server);
        match &result {
            Err(ToolError::Failed { message, .. }) => assert!(
                message.starts_with("DOCUSIGN_ACCESS_TOKEN is not set"),
                "{tool}: {message}"
            ),
            other => panic!("{tool}: {other:?}"),
        }
    }
    assert_eq!(
        server.requests().len(),
        sent_before,
        "no DocuSign request without DocuSign's own credential"
    );

    // The production build: no DocuSign client, so an approved call of
    // either write is the tool error that nothing was sent, and no tunnel
    // opens; its arguments are still checked first.
    for (tool, arguments, malformed) in [
        (create, draft_arguments(), with("email_subject", json!(""))),
        (
            send,
            json!({"account_id": ACCOUNT, "envelope_id": DRAFT}),
            json!({"account_id": ACCOUNT, "envelope_id": "../e"}),
        ),
    ] {
        for (arguments, valid) in [(arguments, true), (malformed, false)] {
            let mut session = Session::start(
                SUITE,
                &format!("production-{tool}-{valid}"),
                &["docusign-pandadoc", "--mode", "write-gated"],
                FixtureSet::default(),
                // The executor's environment as the manifest declares it
                // since S3a: `pandadoc-write-oauth` only, no DocuSign
                // variable.
                &[
                    (
                        docusign_pandadoc::PANDADOC_CREDENTIAL_ENV,
                        "ah_broker_ref:pandadoc:pandadoc-write-oauth",
                    ),
                    (ah_mcp_connector::APPROVED_CALL_ENV, KEY),
                ],
            )
            .await;
            let answer = session.call_keyed(tool, arguments, KEY).await;
            if valid {
                assert_eq!(answer["result"]["isError"], true, "{tool}: {answer}");
                let text = answer["result"]["content"][0]["text"].as_str().unwrap_or_default();
                assert!(
                    text.contains("cannot reach DocuSign yet") && text.contains("Nothing was sent"),
                    "{tool}: {answer}"
                );
            } else {
                assert_eq!(answer["error"]["code"], -32602, "{tool}: {answer}");
            }
            let connects = session.proxy.connects();
            let requests = session.finish().await;
            assert!(requests.is_empty(), "{tool}: {requests:?}");
            assert!(connects.is_empty(), "{tool}: no tunnel: {connects:?}");
        }
    }
}
