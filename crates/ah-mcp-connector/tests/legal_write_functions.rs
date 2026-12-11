// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The write tools of the legal and knowledge connectors, served by the
//! built `ah-mcp-connector` binary over real pipes (milestone M6;
//! `specs/Department-SaaS-Connectors.md` § Legal and knowledge connector
//! handlers, "The write-gated mode" and "Write tools"): which mode lists
//! them, that a session-side call of one is never executed, and that an
//! approved execution sends exactly the specified request.
//!
//! Slice S1 covers the `notion` connector, slice S2 the PandaDoc tools of
//! `docusign-pandadoc` and slice S3a its DocuSign tools. The shared tests are
//! tables over connectors, so the Google Workspace slice adds its rows and
//! cases to the same tests rather than writing new ones. The DocuSign
//! writes' exact requests are shown in process
//! (`legal_docusign_in_process.rs`), because no production build can reach
//! DocuSign until the per-tenant host template exists; here they are listed
//! by mode and never run from the session.
//!
//! An approved execution is driven the way the approved-call executor
//! (`ah extensions connector-call`) drives it: the process is started with
//! `AH_CONNECTOR_APPROVED_CALL` set to the proposal id and the executor's
//! write credential in the connector's variable, and its one `tools/call`
//! carries that id in `params._meta` (`ah_mcp_connector::approved`). A
//! process executes one approved call, so every approved call here runs in a
//! process of its own. The executor itself, its broker and the vault are
//! exercised by `crates/ah-cli/tests/connector_builtin_approved_call.rs`.
//!
//! What is a stand-in, and why:
//!
//! - **The SaaS APIs are fixture replays** inside an `InterceptingProxy`. A
//!   test cannot hold a live Notion integration or PandaDoc account, and
//!   the claims are about
//!   the exact request that reaches the provider (method, host, path, query,
//!   headers, body) and that a refused call sends none, which only a
//!   recorder at the receiving end can show. The answers are
//!   **hand-authored** from each provider's public API reference
//!   (`tests/fixtures/legal/*-writes.json`, each entry citing its page and
//!   marked `hand_authored`), not captured traffic.
//! - **The proxy stands in for the egress broker** (M7c), terminating TLS
//!   with a per-test CA for the connector's real production host. The binary
//!   is the production one, its API bases are the compile-time constants,
//!   and it reaches them only because `HTTPS_PROXY` and `SSL_CERT_FILE` say
//!   so. TLS and the certificate checks are real.
//! - **The credentials are broker placeholders** (`ah_broker_ref:…`), the
//!   values a brokered session or executor holds.

mod common;

use ah_mcp_connector::connectors::{docusign_pandadoc, notion};
use ah_mcp_connector::test_support::{FixtureSet, RecordedRequest};
use common::{Session, legal_fixtures, manifest_idempotent_tools, manifest_tiers};
use serde_json::{Map, Value, json};

const SUITE: &str = "legal_write_functions";

/// The proposal id an approved call executes under.
const KEY: &str = "prop_01JE6N0T10N000000000000001";

/// The executor's Notion credential (`notion-write-token`) as its broker
/// hands it to the server, and the session's read-only one.
const NOTION_WRITE_TOKEN: &str = "ah_broker_ref:notion:notion-write-token";
const NOTION_SESSION_TOKEN: &str = "ah_broker_ref:notion:notion-integration-token";

/// The executor's PandaDoc credential (`pandadoc-write-oauth`, scopes `read`
/// and `write`) and the session's read-only one (`pandadoc-oauth`).
const PANDADOC_WRITE_TOKEN: &str = "ah_broker_ref:pandadoc:pandadoc-write-oauth";
const PANDADOC_SESSION_TOKEN: &str = "ah_broker_ref:pandadoc:pandadoc-oauth";

/// The session's DocuSign credential (`docusign-oauth`, scope `signature`,
/// which operator decision (a) removes in M6 S3b). The executor has no
/// DocuSign credential until S3b.
const DOCUSIGN_SESSION_TOKEN: &str = "ah_broker_ref:docusign:docusign-oauth";
const DOCUSIGN_ACCOUNT: &str = "8f1c2d3e-4a5b-4c6d-8e7f-9a0b1c2d3e4f";
const DOCUSIGN_DRAFT: &str = "93be49ab-afa0-4adf-933c-f752070d71ec";

const PANDADOC_TEMPLATE: &str = "hryJY9mqYZHjQCYQuSjRQg";
const PANDADOC_FOLDER: &str = "QMDSzwabfFzTgjW4kUijqQ";
const PANDADOC_NEW_DOCUMENT: &str = "D3okRfgHRX7NEhavcACReB";
/// A document in `document.draft`, the one status PandaDoc sends from.
const PANDADOC_DRAFT: &str = "msFYActMfJHqNTKH8YSvF1";
/// A draft whose template has an approval workflow: a send moves it to
/// `document.waiting_approval`.
const PANDADOC_DRAFT_WITH_APPROVAL: &str = "cKbJ7ptXgMLz3Mo7nTwMyF";
/// A document PandaDoc is still creating (`document.uploaded`).
const PANDADOC_UPLOADED: &str = "mXpGsEBHdSFW97zKXq75hm";
/// A document already sent: what a send repeated after a lost answer finds.
const PANDADOC_SENT: &str = "qhHUDZkpyTwqoxjfsJdeVP";

const NOTION_ROW: &str = "7a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d";
const NOTION_NEW_ROW: &str = "3c4d5e6f-7a8b-4c9d-8e0f-1a2b3c4d5e6f";
const NOTION_MISSING_PAGE: &str = "1b2c3d4e-5f6a-4b7c-8d9e-0f1a2b3c4d5e";
const NOTION_DATABASE: &str = "0f1e2d3c-4b5a-4968-8776-5a4b3c2d1e0f";

/// One connector's write tools as this suite drives them: the handler, its
/// packaged Extension, the variables its executor credentials are injected
/// as with the executor's values of them, and valid arguments for each write
/// tool.
struct WriteConnector {
    handler: &'static str,
    extension: &'static str,
    executor_env: &'static [(&'static str, &'static str)],
    valid_arguments: fn(&str) -> Value,
}

/// The connectors whose write tier is built: Notion (S1), and PandaDoc (S2)
/// with DocuSign (S3a), which share `docusign-pandadoc`. Its executor holds
/// only `pandadoc-write-oauth`: `docusign-write-oauth` is declared with M6
/// S3b, so the executor's environment has no DocuSign variable. Later
/// slices add theirs.
const WRITE_CONNECTORS: &[WriteConnector] = &[
    WriteConnector {
        handler: "notion",
        extension: "notion-knowledge",
        executor_env: &[(notion::CREDENTIAL_ENV, NOTION_WRITE_TOKEN)],
        valid_arguments: |tool| match tool {
            "notion.pages.update" => notion_update_arguments(),
            "notion.databases.create_row" => notion_row_arguments(),
            other => panic!("no arguments for {other}"),
        },
    },
    WriteConnector {
        handler: "docusign-pandadoc",
        extension: "docusign-pandadoc-legal",
        executor_env: &[(
            docusign_pandadoc::PANDADOC_CREDENTIAL_ENV,
            PANDADOC_WRITE_TOKEN,
        )],
        valid_arguments: |tool| match tool {
            "pandadoc.documents.create_from_template" => pandadoc_create_arguments(),
            "pandadoc.documents.send" => pandadoc_send_arguments(),
            "docusign.envelopes.create_draft" => docusign_draft_arguments(),
            "docusign.envelopes.send" => docusign_send_arguments(),
            other => panic!("no arguments for {other}"),
        },
    },
];

fn notion_update_arguments() -> Value {
    json!({"page_id": NOTION_ROW, "properties": {
        "Status": {"status": {"name": "Under review"}},
        "Renewal": {"date": {"start": "2027-01-15"}},
    }})
}

fn notion_row_arguments() -> Value {
    json!({"database_id": NOTION_DATABASE, "properties": {
        "Name": {"title": [{"text": {"content": "Initech"}}]},
        "Status": {"status": {"name": "Onboarding"}},
    }})
}

/// A draft from the template with every optional field: two recipients (one
/// with names), two template variables and a folder.
fn pandadoc_create_arguments() -> Value {
    json!({
        "template_id": PANDADOC_TEMPLATE,
        "name": "Initech MSA",
        "recipients": [
            {"email": "peter@initech.example", "role": "Client", "first_name": "Peter", "last_name": "Gibbons"},
            {"email": "legal@agent-harbor.example", "role": "Vendor"},
        ],
        "tokens": [
            {"name": "Client.Company", "value": "Initech LLC"},
            {"name": "Term.Months", "value": "24"},
        ],
        "folder_id": PANDADOC_FOLDER,
    })
}

/// A send of the draft with a subject and a message.
fn pandadoc_send_arguments() -> Value {
    json!({
        "document_id": PANDADOC_DRAFT,
        "subject": "Please sign: Acme MSA",
        "message": "Hello Jordan,\nthe MSA is ready for your signature.",
    })
}

/// A DocuSign draft envelope from a template, with an email message.
fn docusign_draft_arguments() -> Value {
    json!({
        "account_id": DOCUSIGN_ACCOUNT,
        "template_id": "b7c1d2e3-f4a5-4b6c-8d7e-9f0a1b2c3d4e",
        "email_subject": "Please sign: Initech NDA",
        "email_blurb": "Hello Peter,\nthe NDA is ready for your signature.",
        "template_roles": [{"role_name": "Client", "name": "Peter Gibbons", "email": "peter@initech.example"}],
    })
}

/// A send of the DocuSign draft envelope.
fn docusign_send_arguments() -> Value {
    json!({"account_id": DOCUSIGN_ACCOUNT, "envelope_id": DOCUSIGN_DRAFT})
}

fn invalid(answer: &Value) -> bool {
    answer["error"]["code"] == -32602
}

/// The not-executed tool error of a write-gated tool called outside an
/// approved execution.
fn not_executed(answer: &Value) -> bool {
    answer["result"]["isError"] == true
        && answer["result"]["structuredContent"]["details"]["executed"] == false
}

/// Run `tool` with `arguments` as one approved call in a process of its own,
/// started as the executor starts it: `--mode mode`, the approved-call
/// variable, and `env` (the executor's credential). Returns the whole answer
/// and every request the process sent.
async fn approved_call(
    name: &str,
    handler: &str,
    mode: &str,
    fixtures: FixtureSet,
    env: &[(&str, &str)],
    tool: &str,
    arguments: Value,
) -> (Value, Vec<RecordedRequest>) {
    let mut env = env.to_vec();
    env.push((ah_mcp_connector::APPROVED_CALL_ENV, KEY));
    let mut session = Session::start(SUITE, name, &[handler, "--mode", mode], fixtures, &env).await;
    let answer = session.call_keyed(tool, arguments, KEY).await;
    (answer, session.finish().await)
}

/// `read-only` lists only the read tier and `write-gated` adds the write
/// tier, after it and in the manifest's order. In `write-gated` mode a call
/// of a write tool that is not an approved execution (a plain call, and one
/// carrying an idempotency key in a process the executor did not start) is
/// the not-executed tool error, even with valid arguments and a credential
/// present. In `read-only` mode a write tool is an unknown tool (`-32602`),
/// so an approved call of one fails too, and the executor records it as
/// `execution_failed`. Nothing reaches the network in any of these.
#[tokio::test]
async fn each_legal_tool_is_listed_by_mode_and_runs_only_as_an_approved_execution() {
    for connector in WRITE_CONNECTORS {
        let (read, write, _) = manifest_tiers(connector.extension);
        assert!(
            !write.is_empty(),
            "{} has a write tier",
            connector.extension
        );
        match connector.handler {
            "notion" => {
                assert_eq!(write, notion::WRITE_TOOLS);
                assert_eq!(
                    manifest_idempotent_tools(connector.extension),
                    notion::IDEMPOTENT_WRITE_TOOLS,
                    "the handler's idempotent writes are the manifest's"
                );
            }
            "docusign-pandadoc" => {
                assert_eq!(write, docusign_pandadoc::WRITE_TOOLS);
                // No write is idempotent: a second PandaDoc create adds a
                // second document and what a second send answers is not
                // documented; a second DocuSign draft adds a second envelope,
                // and its send's status read and `PUT` are two requests. So
                // the executor never re-sends any of them.
                assert!(
                    manifest_idempotent_tools(connector.extension).is_empty(),
                    "{}",
                    connector.extension
                );
            }
            other => panic!("no write tier expected for {other}"),
        }
        let env = connector.executor_env;
        for mode in ["read-only", "write-gated"] {
            let mut session = Session::start(
                SUITE,
                &format!("modes-{}-{mode}", connector.handler),
                &[connector.handler, "--mode", mode],
                FixtureSet::default(),
                env,
            )
            .await;
            let listed = session.list().await;
            let mut expected = read.clone();
            if mode == "write-gated" {
                expected.extend(write.iter().cloned());
            }
            assert_eq!(listed, expected, "{} --mode {mode}", connector.handler);
            for tool in &write {
                let arguments = (connector.valid_arguments)(tool);
                let plain = session.call(tool, arguments.clone()).await;
                let keyed = session.call_keyed(tool, arguments, KEY).await;
                for answer in [plain, keyed] {
                    if mode == "read-only" {
                        assert!(invalid(&answer), "{tool} --mode {mode}: {answer}");
                    } else {
                        assert!(not_executed(&answer), "{tool} --mode {mode}: {answer}");
                    }
                }
            }
            let requests = session.finish().await;
            assert!(requests.is_empty(), "{}: {requests:?}", connector.handler);
        }
        // An approved call in `read-only` mode: the tool is unknown.
        for tool in &write {
            let (answer, requests) = approved_call(
                &format!("approved-read-only-{tool}"),
                connector.handler,
                "read-only",
                FixtureSet::default(),
                env,
                tool,
                (connector.valid_arguments)(tool),
            )
            .await;
            assert!(invalid(&answer), "{tool}: {answer}");
            assert!(requests.is_empty(), "{tool}: {requests:?}");
        }
    }
}

/// The one request an approved Notion write sent: to `api.notion.com`
/// through the tunnel, with the executor's credential as a bearer token,
/// `Notion-Version: 2022-06-28`, a JSON body and no idempotency key (Notion
/// takes none). Returns its body.
fn the_notion_write(requests: &[RecordedRequest], method: &str, path: &str) -> Value {
    assert_eq!(requests.len(), 1, "exactly one request: {requests:#?}");
    let request = &requests[0];
    assert_eq!(
        (request.method.as_str(), request.path.as_str()),
        (method, path),
        "{request:#?}"
    );
    assert_eq!(request.tunnel.as_deref(), Some("api.notion.com:443"));
    assert_eq!(request.header("host"), Some("api.notion.com"));
    assert_eq!(
        request.header("authorization"),
        Some(format!("Bearer {NOTION_WRITE_TOKEN}").as_str())
    );
    assert_eq!(request.header("notion-version"), Some("2022-06-28"));
    assert_eq!(request.header("content-type"), Some("application/json"));
    assert_eq!(request.header("accept"), Some("application/json"));
    for (name, _) in &request.headers {
        assert!(
            !name.contains("idempotency"),
            "no idempotency key is sent: {name}"
        );
    }
    serde_json::from_slice(&request.body).expect("a JSON body")
}

/// As an approved execution, through the binary and the TLS-intercepting
/// proxy, each write sends exactly the specified request and returns the
/// specified record:
///
/// - `notion.pages.update`: `PATCH /v1/pages/{page_id}` whose body is
///   `{"properties": …}` exactly as given (never `archived`, `in_trash`,
///   `icon` or `cover`), the page record with its properties flattened as
///   `notion.pages.get` flattens them;
/// - `notion.databases.create_row`: `POST /v1/pages` whose body is the
///   `database_id` parent and the properties (never `children`, `icon`,
///   `cover` or a template).
///
/// Each result carries the proposal id with `provider_deduplicates: false`.
/// A provider refusal is a tool error with Notion's status and body.
/// Malformed arguments are `-32602` and send nothing: an unknown key, a bad
/// id, an empty, oversized or non-object `properties`, a property name out of
/// bounds or blank, a value of a forbidden or unknown type, a value with more
/// than one key or that is not an object.
///
/// The PandaDoc writes (S2) are the same claims for their requests and run
/// at the end, from [`pandadoc_writes_send_exactly_the_specified_requests`].
#[tokio::test]
async fn legal_write_functions_send_exactly_the_specified_requests() {
    let env = [(notion::CREDENTIAL_ENV, NOTION_WRITE_TOKEN)];
    let notion_call = |name: &'static str, tool: &'static str, arguments: Value| {
        approved_call(
            name,
            "notion",
            "write-gated",
            legal_fixtures("notion-writes.json"),
            &env,
            tool,
            arguments,
        )
    };

    // notion.pages.update
    let (answer, requests) = notion_call(
        "notion-pages-update",
        "notion.pages.update",
        notion_update_arguments(),
    )
    .await;
    assert_eq!(answer["result"]["isError"], false, "{answer}");
    let body = the_notion_write(&requests, "PATCH", &format!("/v1/pages/{NOTION_ROW}"));
    assert_eq!(
        body,
        json!({"properties": notion_update_arguments()["properties"]})
    );
    let output = &answer["result"]["structuredContent"];
    assert_eq!(output["connector"], "notion");
    assert_eq!(output["kind"], "page");
    assert_eq!(
        output["record"],
        json!({"source": "notion", "kind": "page", "source_id": NOTION_ROW,
               "url": "https://www.notion.so/Acme-7a1b2c3d4e5f4a6b8c7d9e0f1a2b3c4d",
               "last_edited_at": "2026-11-29T10:15:00.000Z",
               "properties": {"Name": "Acme", "Status": "Under review",
                              "Renewal": {"start": "2027-01-15", "end": null}, "Annual spend": 120000}})
    );
    assert_eq!(output["raw"]["object"], "page");
    assert_eq!(
        output["idempotency"],
        json!({"key": KEY, "provider_deduplicates": false})
    );

    // notion.databases.create_row
    let (answer, requests) = notion_call(
        "notion-databases-create-row",
        "notion.databases.create_row",
        notion_row_arguments(),
    )
    .await;
    assert_eq!(answer["result"]["isError"], false, "{answer}");
    let body = the_notion_write(&requests, "POST", "/v1/pages");
    assert_eq!(
        body,
        json!({"parent": {"database_id": NOTION_DATABASE},
               "properties": notion_row_arguments()["properties"]})
    );
    let output = &answer["result"]["structuredContent"];
    assert_eq!(output["kind"], "page");
    assert_eq!(output["record"]["source_id"], NOTION_NEW_ROW);
    assert_eq!(
        output["record"]["properties"],
        json!({"Name": "Initech", "Status": "Onboarding", "Renewal": null, "Annual spend": null})
    );
    assert_eq!(
        output["idempotency"],
        json!({"key": KEY, "provider_deduplicates": false})
    );

    // Provider refusals are tool errors carrying Notion's status and body.
    for (name, tool, arguments, method, path, status, code) in [
        (
            "notion-refused-update",
            "notion.pages.update",
            json!({"page_id": NOTION_MISSING_PAGE, "properties": {"Status": {"status": {"name": "Active"}}}}),
            "PATCH",
            format!("/v1/pages/{NOTION_MISSING_PAGE}"),
            404,
            "object_not_found",
        ),
        (
            "notion-refused-row",
            "notion.databases.create_row",
            json!({"database_id": NOTION_DATABASE, "properties": {"Status": {"status": {"name": "Onboarding"}}}}),
            "POST",
            "/v1/pages".to_string(),
            400,
            "validation_error",
        ),
    ] {
        let (answer, requests) = notion_call(name, tool, arguments).await;
        assert_eq!(answer["result"]["isError"], true, "{answer}");
        let details = &answer["result"]["structuredContent"]["details"];
        assert_eq!(details["status"], status, "{answer}");
        assert_eq!(details["body"]["code"], code, "{answer}");
        the_notion_write(&requests, method, &path);
    }

    // Malformed arguments: -32602, nothing sent.
    let many: Map<String, Value> =
        (0..101).map(|i| (format!("P{i}"), json!({"number": i}))).collect();
    let at_most: Map<String, Value> =
        (0..100).map(|i| (format!("P{i}"), json!({"number": i}))).collect();
    let status = json!({"Status": {"status": {"name": "Active"}}});
    let update = |properties: Value| json!({"page_id": NOTION_ROW, "properties": properties});
    let mut malformed: Vec<(&str, Value)> = vec![
        // Unknown keys: the page fields the tool never sends.
        (
            "notion.pages.update",
            json!({"page_id": NOTION_ROW, "properties": status, "archived": true}),
        ),
        (
            "notion.pages.update",
            json!({"page_id": NOTION_ROW, "properties": status, "in_trash": true}),
        ),
        (
            "notion.pages.update",
            json!({"page_id": NOTION_ROW, "properties": status, "icon": {"emoji": "x"}}),
        ),
        (
            "notion.pages.update",
            json!({"page_id": NOTION_ROW, "properties": status, "cover": null}),
        ),
        // Bad or missing ids.
        (
            "notion.pages.update",
            json!({"page_id": "a/b", "properties": status}),
        ),
        (
            "notion.pages.update",
            json!({"page_id": "x".repeat(256), "properties": status}),
        ),
        ("notion.pages.update", json!({"properties": status})),
        // `properties` missing, not an object, empty or over 100 entries.
        ("notion.pages.update", json!({"page_id": NOTION_ROW})),
        ("notion.pages.update", update(json!([status]))),
        ("notion.pages.update", update(json!({}))),
        ("notion.pages.update", update(Value::Object(many))),
        // Property names: blank or over 200 characters.
        ("notion.pages.update", update(json!({"": {"number": 1}}))),
        ("notion.pages.update", update(json!({"   ": {"number": 1}}))),
        (
            "notion.pages.update",
            update(json!({"é".repeat(201): {"number": 1}})),
        ),
        // Property values: not an object, no key, two keys, an unknown
        // type, and each type the rule refuses.
        ("notion.pages.update", update(json!({"Status": "Active"}))),
        ("notion.pages.update", update(json!({"Status": {}}))),
        (
            "notion.pages.update",
            update(json!({"Status": {"type": "status", "status": {"name": "Active"}}})),
        ),
        (
            "notion.pages.update",
            update(json!({"Status": {"colour": "red"}})),
        ),
        // create_row: the same rules, plus its own fields.
        ("notion.databases.create_row", json!({"properties": status})),
        (
            "notion.databases.create_row",
            json!({"database_id": "../pages", "properties": status}),
        ),
        (
            "notion.databases.create_row",
            json!({"database_id": NOTION_DATABASE}),
        ),
        (
            "notion.databases.create_row",
            json!({"database_id": NOTION_DATABASE, "properties": status, "children": []}),
        ),
        (
            "notion.databases.create_row",
            json!({"database_id": NOTION_DATABASE, "properties": status, "template": {"type": "default"}}),
        ),
        (
            "notion.databases.create_row",
            json!({"database_id": NOTION_DATABASE, "properties": {"Files": {"files": []}}}),
        ),
    ];
    for forbidden in [
        "files",
        "formula",
        "rollup",
        "created_time",
        "created_by",
        "last_edited_time",
        "last_edited_by",
        "unique_id",
        "verification",
        "button",
    ] {
        malformed.push((
            "notion.pages.update",
            update(json!({"Field": {forbidden: {}}})),
        ));
    }
    for (i, (tool, arguments)) in malformed.into_iter().enumerate() {
        let (answer, requests) = approved_call(
            &format!("notion-malformed-{i}"),
            "notion",
            "write-gated",
            FixtureSet::default(),
            &env,
            tool,
            arguments.clone(),
        )
        .await;
        assert!(invalid(&answer), "{tool} {arguments}: {answer}");
        assert!(requests.is_empty(), "{tool} {arguments}: {requests:?}");
    }

    // The bounds themselves are accepted: 100 properties and a 200-character
    // name, each of an allowed type, reach Notion (which has no fixture for
    // them and answers 404, a provider error).
    for (i, properties) in [
        Value::Object(at_most),
        json!({"é".repeat(200): {"rich_text": []}}),
        json!({"T": {"title": []}, "R": {"rich_text": []}, "N": {"number": 1}, "S": {"select": null},
               "M": {"multi_select": []}, "St": {"status": null}, "D": {"date": null},
               "C": {"checkbox": true}, "U": {"url": null}, "E": {"email": null},
               "Ph": {"phone_number": null}, "Pe": {"people": []}, "Re": {"relation": []}}),
    ]
    .into_iter()
    .enumerate()
    {
        let (answer, requests) = approved_call(
            &format!("notion-bounds-{i}"),
            "notion",
            "write-gated",
            FixtureSet::default(),
            &env,
            "notion.pages.update",
            update(properties.clone()),
        )
        .await;
        assert_eq!(answer["result"]["isError"], true, "{answer}");
        assert_eq!(
            answer["result"]["structuredContent"]["details"]["status"], 404,
            "{answer}"
        );
        let body = the_notion_write(&requests, "PATCH", &format!("/v1/pages/{NOTION_ROW}"));
        assert_eq!(body, json!({"properties": properties}));
    }

    pandadoc_writes_send_exactly_the_specified_requests().await;
}

/// The session's own credential never runs a write: a session-side call in
/// `write-gated` mode with only the session's read token present is the
/// not-executed tool error and sends nothing, whatever its arguments.
#[tokio::test]
async fn a_session_side_notion_write_sends_nothing_with_the_session_credential() {
    let mut session = Session::start(
        SUITE,
        "notion-session-side",
        &["notion", "--mode", "write-gated"],
        legal_fixtures("notion-writes.json"),
        &[(notion::CREDENTIAL_ENV, NOTION_SESSION_TOKEN)],
    )
    .await;
    for (tool, arguments) in [
        ("notion.pages.update", notion_update_arguments()),
        ("notion.databases.create_row", notion_row_arguments()),
        ("notion.pages.update", json!({"page_id": "a/b"})),
    ] {
        let answer = session.call(tool, arguments).await;
        assert!(not_executed(&answer), "{tool}: {answer}");
    }
    let requests = session.finish().await;
    assert!(requests.is_empty(), "{requests:?}");
}

/// The one request an approved PandaDoc write sent: to `api.pandadoc.com`
/// through the tunnel, with the executor's `pandadoc-write-oauth` as a bearer
/// token (never the session's `pandadoc-oauth`), a JSON body and no
/// idempotency key (PandaDoc takes none). Returns its body as an object.
fn the_pandadoc_write(requests: &[RecordedRequest], path: &str) -> Map<String, Value> {
    assert_eq!(requests.len(), 1, "exactly one request: {requests:#?}");
    let request = &requests[0];
    assert_eq!(
        (request.method.as_str(), request.path.as_str()),
        ("POST", path),
        "{request:#?}"
    );
    assert_eq!(request.tunnel.as_deref(), Some("api.pandadoc.com:443"));
    assert_eq!(request.header("host"), Some("api.pandadoc.com"));
    assert_eq!(
        request.header("authorization"),
        Some(format!("Bearer {PANDADOC_WRITE_TOKEN}").as_str())
    );
    assert_eq!(request.header("content-type"), Some("application/json"));
    assert_eq!(request.header("accept"), Some("application/json"));
    for (name, _) in &request.headers {
        assert!(
            !name.contains("idempotency"),
            "no idempotency key is sent: {name}"
        );
    }
    match serde_json::from_slice(&request.body).expect("a JSON body") {
        Value::Object(body) => body,
        other => panic!("the body is a JSON object: {other}"),
    }
}

/// Run a PandaDoc write as one approved call with the executor's
/// `pandadoc-write-oauth`, in `write-gated` mode, behind a proxy replaying
/// `pandadoc-writes.json` when `fixtures` is set (and answering nothing
/// otherwise).
async fn pandadoc_call(
    name: &str,
    tool: &str,
    arguments: Value,
    fixtures: bool,
) -> (Value, Vec<RecordedRequest>) {
    let fixtures = if fixtures {
        legal_fixtures("pandadoc-writes.json")
    } else {
        FixtureSet::default()
    };
    approved_call(
        name,
        "docusign-pandadoc",
        "write-gated",
        fixtures,
        &[(
            docusign_pandadoc::PANDADOC_CREDENTIAL_ENV,
            PANDADOC_WRITE_TOKEN,
        )],
        tool,
        arguments,
    )
    .await
}

/// Whether `value` holds a key `key` at any depth.
fn holds_key(value: &Value, key: &str) -> bool {
    match value {
        Value::Object(map) => map.contains_key(key) || map.values().any(|v| holds_key(v, key)),
        Value::Array(items) => items.iter().any(|v| holds_key(v, key)),
        _ => false,
    }
}

/// As an approved execution, through the binary and the TLS-intercepting
/// proxy, each PandaDoc write sends exactly the specified request and
/// returns the specified `contract` record
/// (`specs/Department-SaaS-Connectors.md` § Legal and knowledge connector
/// handlers, "Write tools"):
///
/// - `pandadoc.documents.create_from_template`: `POST /public/v1/documents`
///   whose body is `name`, `template_uuid`, `recipients` (`email`, `role`
///   and only the names given), `tokens` and `folder_uuid` only when given,
///   and nothing else (no pricing tables, fields, images, content
///   placeholders or metadata). The record is the listing's, status
///   `uploaded`.
/// - `pandadoc.documents.send`: `POST /public/v1/documents/{id}/send` whose
///   body is `subject` and `message` only when given (`{}` with neither),
///   never `silent`, `sender`, `reply_to`, `forwarding_settings` or
///   `selected_approvers`. The record is the listing's plus `recipients` as
///   `{signer_name, email}`, and no recipient's `shared_link` (the signing
///   link PandaDoc returns) reaches the result, in the record or the raw
///   answer. A template with an approval workflow answers
///   `document.waiting_approval`, which the record reports as it is.
///
/// PandaDoc sends only a document in `document.draft`, and the function does
/// not read the status first: a document still `uploaded`, and one already
/// `sent` (what a send repeated after a lost answer finds), is PandaDoc's
/// refusal, a tool error carrying its status and body, after the one send
/// and nothing else. (The page documents `409` for the first; what it
/// answers for the second is not documented, so its `409` here is
/// hand-authored, and the claim does not depend on the code.)
///
/// Each result carries the proposal id with `provider_deduplicates: false`.
/// Malformed arguments are `-32602` and send nothing; the bounds themselves
/// are accepted.
///
/// Part of `legal_write_functions_send_exactly_the_specified_requests`, the
/// one test of every connector's write requests (the module documentation).
async fn pandadoc_writes_send_exactly_the_specified_requests() {
    let create = "pandadoc.documents.create_from_template";
    let send = "pandadoc.documents.send";

    // create_from_template, with every optional field.
    let (answer, requests) =
        pandadoc_call("pandadoc-create", create, pandadoc_create_arguments(), true).await;
    assert_eq!(answer["result"]["isError"], false, "{answer}");
    let body = the_pandadoc_write(&requests, "/public/v1/documents");
    assert_eq!(
        Value::Object(body),
        json!({
            "name": "Initech MSA",
            "template_uuid": PANDADOC_TEMPLATE,
            "recipients": [
                {"email": "peter@initech.example", "role": "Client", "first_name": "Peter", "last_name": "Gibbons"},
                {"email": "legal@agent-harbor.example", "role": "Vendor"},
            ],
            "tokens": [
                {"name": "Client.Company", "value": "Initech LLC"},
                {"name": "Term.Months", "value": "24"},
            ],
            "folder_uuid": PANDADOC_FOLDER,
        })
    );
    let output = &answer["result"]["structuredContent"];
    assert_eq!(output["connector"], "docusign-pandadoc");
    assert_eq!(output["kind"], "contract");
    assert_eq!(
        output["record"],
        json!({"source": "pandadoc", "kind": "contract", "source_id": PANDADOC_NEW_DOCUMENT,
               "name": "Initech MSA", "status": "uploaded",
               "created_at": "2026-11-29T10:00:00.000000Z",
               "modified_at": "2026-11-29T10:00:00.000000Z", "expires_at": null})
    );
    assert_eq!(output["raw"]["status"], "document.uploaded");
    assert_eq!(
        output["idempotency"],
        json!({"key": KEY, "provider_deduplicates": false})
    );

    // create_from_template, with only the required fields: no `tokens`,
    // `folder_uuid` or recipient names are sent.
    let (answer, requests) = pandadoc_call(
        "pandadoc-create-minimal",
        create,
        json!({"template_id": PANDADOC_TEMPLATE, "name": "Globex NDA",
               "recipients": [{"email": "bill@globex.example", "role": "Client"}]}),
        true,
    )
    .await;
    assert_eq!(answer["result"]["isError"], false, "{answer}");
    let body = the_pandadoc_write(&requests, "/public/v1/documents");
    assert_eq!(
        Value::Object(body),
        json!({"name": "Globex NDA", "template_uuid": PANDADOC_TEMPLATE,
               "recipients": [{"email": "bill@globex.example", "role": "Client"}]})
    );
    assert_eq!(
        answer["result"]["structuredContent"]["record"]["source_id"],
        "Fq8nWm2LkP4rTx6yZa9bCd"
    );

    // send, with a subject and a message.
    let (answer, requests) =
        pandadoc_call("pandadoc-send", send, pandadoc_send_arguments(), true).await;
    assert_eq!(answer["result"]["isError"], false, "{answer}");
    let body = the_pandadoc_write(
        &requests,
        &format!("/public/v1/documents/{PANDADOC_DRAFT}/send"),
    );
    for never in [
        "silent",
        "sender",
        "reply_to",
        "forwarding_settings",
        "selected_approvers",
    ] {
        assert!(!body.contains_key(never), "{never} is never sent: {body:?}");
    }
    assert_eq!(
        Value::Object(body),
        json!({"subject": "Please sign: Acme MSA",
               "message": "Hello Jordan,\nthe MSA is ready for your signature."})
    );
    let output = &answer["result"]["structuredContent"];
    assert_eq!(output["kind"], "contract");
    assert_eq!(
        output["record"],
        json!({"source": "pandadoc", "kind": "contract", "source_id": PANDADOC_DRAFT,
        "name": "Acme MSA", "status": "sent",
        "created_at": "2026-11-10T10:00:00.000000Z",
        "modified_at": "2026-11-29T11:00:00.000000Z",
        "expires_at": "2027-01-28T11:00:00.000000Z",
        "recipients": [
            {"signer_name": "Jordan Blake", "email": "jordan@acme.example"},
            {"signer_name": "Dana", "email": "dana@example.com"},
        ]})
    );
    assert_eq!(output["raw"]["status"], "document.sent");
    assert_eq!(
        output["raw"]["recipients"][0]["email"],
        "jordan@acme.example"
    );
    assert!(
        !holds_key(output, "shared_link") && !answer.to_string().contains("token=a1b2"),
        "no signing link reaches the session: {answer}"
    );
    assert_eq!(
        output["idempotency"],
        json!({"key": KEY, "provider_deduplicates": false})
    );

    // send with neither subject nor message: the body is `{}`, so PandaDoc
    // uses its defaults and still emails the recipients.
    let (answer, requests) = pandadoc_call(
        "pandadoc-send-defaults",
        send,
        json!({"document_id": PANDADOC_DRAFT_WITH_APPROVAL}),
        true,
    )
    .await;
    assert_eq!(answer["result"]["isError"], false, "{answer}");
    let body = the_pandadoc_write(
        &requests,
        &format!("/public/v1/documents/{PANDADOC_DRAFT_WITH_APPROVAL}/send"),
    );
    assert!(body.is_empty(), "{body:?}");
    let record = &answer["result"]["structuredContent"]["record"];
    assert_eq!(record["status"], "waiting_approval");
    assert_eq!(
        record["recipients"],
        json!([{"signer_name": "Bill Lumbergh", "email": "bill@globex.example"}])
    );
    assert!(!holds_key(&answer, "shared_link"), "{answer}");

    // PandaDoc's refusals: a status other than draft (still uploaded; already
    // sent, as a repeat after a lost answer finds it) and a role the template
    // does not define. One request each, then a tool error with its status.
    for (name, tool, arguments, path, status) in [
        (
            "pandadoc-send-uploaded",
            send,
            json!({"document_id": PANDADOC_UPLOADED}),
            format!("/public/v1/documents/{PANDADOC_UPLOADED}/send"),
            409,
        ),
        (
            "pandadoc-send-repeated",
            send,
            json!({"document_id": PANDADOC_SENT, "message": "Please sign"}),
            format!("/public/v1/documents/{PANDADOC_SENT}/send"),
            409,
        ),
        (
            "pandadoc-create-unknown-role",
            create,
            json!({"template_id": PANDADOC_TEMPLATE, "name": "Initech MSA",
                   "recipients": [{"email": "peter@initech.example", "role": "Signer"}]}),
            "/public/v1/documents".to_string(),
            400,
        ),
    ] {
        let (answer, requests) = pandadoc_call(name, tool, arguments, true).await;
        assert_eq!(answer["result"]["isError"], true, "{name}: {answer}");
        let details = &answer["result"]["structuredContent"]["details"];
        assert_eq!(details["status"], status, "{name}: {answer}");
        assert!(details["body"].is_object(), "{name}: {answer}");
        the_pandadoc_write(&requests, &path);
    }

    // Malformed arguments: -32602, nothing sent.
    let recipient = json!({"email": "peter@initech.example", "role": "Client"});
    let with = |key: &str, value: Value| {
        let mut arguments = pandadoc_create_arguments();
        arguments[key] = value;
        arguments
    };
    let with_recipient = |recipient: Value| with("recipients", json!([recipient]));
    let with_token = |token: Value| with("tokens", json!([token]));
    let without = |key: &str| {
        let mut arguments = pandadoc_create_arguments();
        arguments.as_object_mut().unwrap().remove(key);
        arguments
    };
    let tokens = |count: usize| -> Value {
        (0..count).map(|i| json!({"name": format!("Var.{i}"), "value": "x"})).collect()
    };
    let recipients = |count: usize| -> Value {
        (0..count)
            .map(|i| json!({"email": format!("r{i}@initech.example"), "role": format!("Role {i}")}))
            .collect()
    };
    let mut malformed: Vec<(&str, Value)> = vec![
        // Required fields missing.
        (create, without("template_id")),
        (create, without("name")),
        (create, without("recipients")),
        // Ids.
        (create, with("template_id", json!("a/b"))),
        (create, with("template_id", json!("x".repeat(256)))),
        (create, with("folder_id", json!("../folders"))),
        // `name`: blank, over 255 characters, a control character, not text.
        (create, with("name", json!(""))),
        (create, with("name", json!("   "))),
        (create, with("name", json!("é".repeat(256)))),
        (create, with("name", json!("MSA\u{7}"))),
        (create, with("name", json!(5))),
        // `recipients`: not an array, empty, over 50, an entry not an object.
        (create, with("recipients", recipient.clone())),
        (create, with("recipients", json!([]))),
        (create, with("recipients", recipients(51))),
        (create, with("recipients", json!(["peter@initech.example"]))),
        // A recipient: no address, not a plain address, no role (PandaDoc
        // would add it as a CC), a blank or overlong role, a blank or
        // overlong name, a field the tool never sends.
        (create, with_recipient(json!({"role": "Client"}))),
        (
            create,
            with_recipient(json!({"email": "peter@initech", "role": "Client"})),
        ),
        (
            create,
            with_recipient(json!({"email": "Peter <peter@initech.example>", "role": "Client"})),
        ),
        (
            create,
            with_recipient(json!({"email": "peter@initech.example"})),
        ),
        (
            create,
            with_recipient(json!({"email": "peter@initech.example", "role": null})),
        ),
        (
            create,
            with_recipient(json!({"email": "peter@initech.example", "role": " "})),
        ),
        (
            create,
            with_recipient(json!({"email": "peter@initech.example", "role": "r".repeat(101)})),
        ),
        (
            create,
            with_recipient(
                json!({"email": "peter@initech.example", "role": "Client", "first_name": ""}),
            ),
        ),
        (
            create,
            with_recipient(
                json!({"email": "peter@initech.example", "role": "Client", "last_name": "é".repeat(101)}),
            ),
        ),
        (
            create,
            with_recipient(
                json!({"email": "peter@initech.example", "role": "Client", "signing_order": 1}),
            ),
        ),
        (
            create,
            with_recipient(
                json!({"email": "peter@initech.example", "role": "Client", "phone": "+15550100"}),
            ),
        ),
        // `tokens`: not an array, over 100, an entry not an object, a
        // missing, blank, overlong or repeated name, a missing, blank,
        // overlong or non-text value, a field the tool never sends.
        (create, with("tokens", json!({"name": "A", "value": "b"}))),
        (create, with("tokens", tokens(101))),
        (create, with("tokens", json!(["Client.Company"]))),
        (create, with_token(json!({"value": "x"}))),
        (create, with_token(json!({"name": " ", "value": "x"}))),
        (
            create,
            with_token(json!({"name": "n".repeat(101), "value": "x"})),
        ),
        (
            create,
            with(
                "tokens",
                json!([{"name": "A", "value": "1"}, {"name": "A", "value": "2"}]),
            ),
        ),
        (create, with_token(json!({"name": "A"}))),
        (create, with_token(json!({"name": "A", "value": "  "}))),
        (
            create,
            with_token(json!({"name": "A", "value": "v".repeat(4001)})),
        ),
        (create, with_token(json!({"name": "A", "value": 24}))),
        (
            create,
            with_token(json!({"name": "A", "value": "b", "type": "text"})),
        ),
    ];
    // Unknown keys: the document fields the tool never sends, and the
    // provider's own spelling of the fields it does.
    for key in [
        "pricing_tables",
        "fields",
        "images",
        "content_placeholders",
        "metadata",
        "owner",
        "tags",
        "template_uuid",
        "folder_uuid",
    ] {
        malformed.push((create, with(key, json!({}))));
    }
    // send: the id, the text bounds, and every field the tool never sends.
    for arguments in [
        json!({}),
        json!({"document_id": "../documents"}),
        json!({"document_id": PANDADOC_DRAFT, "subject": ""}),
        json!({"document_id": PANDADOC_DRAFT, "subject": "  "}),
        json!({"document_id": PANDADOC_DRAFT, "subject": "s".repeat(256)}),
        json!({"document_id": PANDADOC_DRAFT, "subject": 1}),
        json!({"document_id": PANDADOC_DRAFT, "message": ""}),
        json!({"document_id": PANDADOC_DRAFT, "message": "m".repeat(5001)}),
        json!({"document_id": PANDADOC_DRAFT, "message": "a\u{0}b"}),
        json!({"document_id": PANDADOC_DRAFT, "silent": true}),
        json!({"document_id": PANDADOC_DRAFT, "silent": false}),
        json!({"document_id": PANDADOC_DRAFT, "sender": {"email": "ceo@agent-harbor.example"}}),
        json!({"document_id": PANDADOC_DRAFT, "reply_to": "ceo@agent-harbor.example"}),
        json!({"document_id": PANDADOC_DRAFT, "forwarding_settings": {"forwarding_allowed": true}}),
        json!({"document_id": PANDADOC_DRAFT, "selected_approvers": {"steps": []}}),
    ] {
        malformed.push((send, arguments));
    }
    for (i, (tool, arguments)) in malformed.into_iter().enumerate() {
        let (answer, requests) = pandadoc_call(
            &format!("pandadoc-malformed-{i}"),
            tool,
            arguments.clone(),
            false,
        )
        .await;
        assert!(invalid(&answer), "{tool} {arguments}: {answer}");
        assert!(requests.is_empty(), "{tool} {arguments}: {requests:?}");
    }

    // The bounds themselves are accepted and reach PandaDoc (which has no
    // fixture for them and answers 404, a provider error), sent as given.
    let at_most = json!({
        "template_id": PANDADOC_TEMPLATE,
        "name": "é".repeat(255),
        "recipients": recipients(49).as_array().unwrap().iter().cloned().chain([json!({
            "email": "last@initech.example", "role": "r".repeat(100),
            "first_name": "f".repeat(100), "last_name": "é".repeat(100)})]).collect::<Vec<_>>(),
        "tokens": tokens(99).as_array().unwrap().iter().cloned()
            .chain([json!({"name": "n".repeat(100), "value": "v".repeat(4000)})]).collect::<Vec<_>>(),
        "folder_id": "f".repeat(255),
    });
    let (answer, requests) =
        pandadoc_call("pandadoc-create-bounds", create, at_most.clone(), false).await;
    assert_eq!(answer["result"]["isError"], true, "{answer}");
    assert_eq!(
        answer["result"]["structuredContent"]["details"]["status"], 404,
        "{answer}"
    );
    let body = the_pandadoc_write(&requests, "/public/v1/documents");
    assert_eq!(body["name"], at_most["name"]);
    assert_eq!(body["recipients"], at_most["recipients"]);
    assert_eq!(body["tokens"], at_most["tokens"]);
    assert_eq!(body["folder_uuid"], at_most["folder_id"]);
    let subject = "s".repeat(255);
    let message = "m".repeat(5000);
    let (answer, requests) = pandadoc_call(
        "pandadoc-send-bounds",
        send,
        json!({"document_id": "d".repeat(255), "subject": subject, "message": message}),
        false,
    )
    .await;
    assert_eq!(
        answer["result"]["structuredContent"]["details"]["status"], 404,
        "{answer}"
    );
    let path = format!("/public/v1/documents/{}/send", "d".repeat(255));
    let body = the_pandadoc_write(&requests, &path);
    assert_eq!(
        Value::Object(body),
        json!({"subject": subject, "message": message})
    );
}

/// The session's own credential never runs a PandaDoc write: a session-side
/// call in `write-gated` mode with only the session's read-only
/// `pandadoc-oauth` present is the not-executed tool error and sends nothing,
/// whatever its arguments, even with every fixture ready to answer.
#[tokio::test]
async fn a_session_side_pandadoc_write_sends_nothing_with_the_session_credential() {
    let mut session = Session::start(
        SUITE,
        "pandadoc-session-side",
        &["docusign-pandadoc", "--mode", "write-gated"],
        legal_fixtures("pandadoc-writes.json"),
        &[(
            docusign_pandadoc::PANDADOC_CREDENTIAL_ENV,
            PANDADOC_SESSION_TOKEN,
        )],
    )
    .await;
    for (tool, arguments) in [
        (
            "pandadoc.documents.create_from_template",
            pandadoc_create_arguments(),
        ),
        ("pandadoc.documents.send", pandadoc_send_arguments()),
        (
            "pandadoc.documents.send",
            json!({"document_id": PANDADOC_DRAFT, "silent": true}),
        ),
    ] {
        let answer = session.call(tool, arguments.clone()).await;
        assert!(not_executed(&answer), "{tool} {arguments}: {answer}");
        let keyed = session.call_keyed(tool, arguments.clone(), KEY).await;
        assert!(not_executed(&keyed), "{tool} {arguments}: {keyed}");
    }
    let requests = session.finish().await;
    assert!(requests.is_empty(), "{requests:?}");
}

/// The session's own DocuSign credential never runs a DocuSign write (M6
/// S3a): a session-side call in `write-gated` mode with only the session's
/// `docusign-oauth` present (and the PandaDoc one) is the not-executed tool
/// error and sends nothing, plain or carrying an idempotency key in a
/// process the executor did not start, valid or not. (The production build
/// has no DocuSign client in any case; the claim is that the session's call
/// is refused before the write function, as the in-process handler test
/// shows with a client present.)
#[tokio::test]
async fn a_session_side_docusign_write_sends_nothing_with_the_session_credential() {
    let mut session = Session::start(
        SUITE,
        "docusign-session-side",
        &["docusign-pandadoc", "--mode", "write-gated"],
        FixtureSet::default(),
        &[
            (
                docusign_pandadoc::DOCUSIGN_CREDENTIAL_ENV,
                DOCUSIGN_SESSION_TOKEN,
            ),
            (
                docusign_pandadoc::PANDADOC_CREDENTIAL_ENV,
                PANDADOC_SESSION_TOKEN,
            ),
        ],
    )
    .await;
    for (tool, arguments) in [
        (
            "docusign.envelopes.create_draft",
            docusign_draft_arguments(),
        ),
        ("docusign.envelopes.send", docusign_send_arguments()),
        (
            "docusign.envelopes.send",
            json!({"account_id": DOCUSIGN_ACCOUNT, "envelope_id": "../e"}),
        ),
    ] {
        let answer = session.call(tool, arguments.clone()).await;
        assert!(not_executed(&answer), "{tool} {arguments}: {answer}");
        let keyed = session.call_keyed(tool, arguments.clone(), KEY).await;
        assert!(not_executed(&keyed), "{tool} {arguments}: {keyed}");
    }
    let connects = session.proxy.connects();
    let requests = session.finish().await;
    assert!(requests.is_empty(), "{requests:?}");
    assert!(connects.is_empty(), "{connects:?}");
}

/// Each write tool's `inputSchema` states the text rules its write function
/// checks (§ Legal and knowledge connector handlers, "Write tools": "Each
/// `inputSchema` rejects unknown keys and the function checks the same
/// rules", "Text arguments have the stated character bounds and may not be
/// blank"). Every bounded text field nested in the PandaDoc create (a
/// recipient's `role`, `first_name` and `last_name`, a template variable's
/// `name` and `value`) and in the DocuSign draft (`email_subject`,
/// `email_blurb`, a template role's `role_name` and signer `name`) is listed
/// in `write-gated` mode as a string of 1 to its bound characters that holds
/// a non-blank character (`pattern: \S`); and the function accepts exactly
/// that many characters and refuses one more, or a blank value, as invalid
/// arguments. Listing sends nothing.
#[tokio::test]
async fn each_legal_write_schema_states_the_text_bounds_its_function_checks() {
    let create = "pandadoc.documents.create_from_template";
    let draft = "docusign.envelopes.create_draft";
    let mut session = Session::start(
        SUITE,
        "write-schema-text-bounds",
        &["docusign-pandadoc", "--mode", "write-gated"],
        FixtureSet::default(),
        &[],
    )
    .await;
    let answer = session
        .connector
        .request(
            &json!({"jsonrpc": "2.0", "id": 1000, "method": "tools/list"}),
            &mut session.log,
        )
        .await;
    let schema = |tool: &str| -> Value {
        answer["result"]["tools"]
            .as_array()
            .and_then(|tools| tools.iter().find(|entry| entry["name"] == tool))
            .map(|entry| entry["inputSchema"].clone())
            .unwrap_or_else(|| panic!("{tool} is listed: {answer}"))
    };
    let (create_schema, draft_schema) = (schema(create), schema(draft));
    // The tool, where its schema lists the field, where the arguments hold
    // it, and its bound in characters.
    let cases = [
        (
            create,
            "/properties/recipients/items/properties/role",
            "/recipients/0/role",
            docusign_pandadoc::MAX_RECIPIENT_TEXT_CHARS,
        ),
        (
            create,
            "/properties/recipients/items/properties/first_name",
            "/recipients/0/first_name",
            docusign_pandadoc::MAX_RECIPIENT_TEXT_CHARS,
        ),
        (
            create,
            "/properties/recipients/items/properties/last_name",
            "/recipients/0/last_name",
            docusign_pandadoc::MAX_RECIPIENT_TEXT_CHARS,
        ),
        (
            create,
            "/properties/tokens/items/properties/name",
            "/tokens/0/name",
            docusign_pandadoc::MAX_TOKEN_NAME_CHARS,
        ),
        (
            create,
            "/properties/tokens/items/properties/value",
            "/tokens/0/value",
            docusign_pandadoc::MAX_TOKEN_VALUE_CHARS,
        ),
        (
            draft,
            "/properties/email_subject",
            "/email_subject",
            docusign_pandadoc::MAX_EMAIL_SUBJECT_CHARS,
        ),
        (
            draft,
            "/properties/email_blurb",
            "/email_blurb",
            docusign_pandadoc::MAX_EMAIL_BLURB_CHARS,
        ),
        (
            draft,
            "/properties/template_roles/items/properties/role_name",
            "/template_roles/0/role_name",
            docusign_pandadoc::MAX_TEMPLATE_ROLE_TEXT_CHARS,
        ),
        (
            draft,
            "/properties/template_roles/items/properties/name",
            "/template_roles/0/name",
            docusign_pandadoc::MAX_TEMPLATE_ROLE_TEXT_CHARS,
        ),
    ];
    for (tool, schema_at, argument_at, bound) in cases {
        let listed = if tool == create {
            &create_schema
        } else {
            &draft_schema
        };
        let field = listed.pointer(schema_at).cloned().unwrap_or(Value::Null);
        assert_eq!(
            (
                &field["type"],
                &field["minLength"],
                &field["maxLength"],
                &field["pattern"]
            ),
            (&json!("string"), &json!(1), &json!(bound), &json!("\\S")),
            "{tool} {schema_at}: {field}"
        );
        let checked = |value: String| {
            let mut arguments = if tool == create {
                pandadoc_create_arguments()
            } else {
                docusign_draft_arguments()
            };
            *arguments.pointer_mut(argument_at).expect("the field is in the valid arguments") =
                Value::String(value);
            let arguments = arguments.as_object().expect("an object").clone();
            if tool == create {
                docusign_pandadoc::document_from_template_body(&arguments).map(|_| ())
            } else {
                docusign_pandadoc::draft_envelope_request(&arguments).map(|_| ())
            }
        };
        assert!(
            checked("é".repeat(bound)).is_ok(),
            "{tool} {argument_at}: {bound} characters are accepted"
        );
        for refused in ["é".repeat(bound + 1), "   ".to_string()] {
            let result = checked(refused.clone());
            assert!(
                matches!(
                    result,
                    Err(ah_mcp_connector::ToolError::InvalidArguments(_))
                ),
                "{tool} {argument_at} ({} characters): {result:?}",
                refused.chars().count()
            );
        }
    }
    let requests = session.finish().await;
    assert!(requests.is_empty(), "{requests:?}");
}
