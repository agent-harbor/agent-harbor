// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The write tools of the legal and knowledge connectors, served by the
//! built `ah-mcp-connector` binary over real pipes (milestone M6;
//! `specs/Department-SaaS-Connectors.md` § Legal and knowledge connector
//! handlers, "The write-gated mode" and "Write tools"): which mode lists
//! them, that a session-side call of one is never executed, and that an
//! approved execution sends exactly the specified request.
//!
//! This slice (S1) covers the `notion` connector. Each test is a table over
//! connectors, so the Google Workspace and PandaDoc slices add their rows and
//! cases to the same tests rather than writing new ones.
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
//!   test cannot hold a live Notion integration, and the claims are about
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

use ah_mcp_connector::connectors::notion;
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

const NOTION_ROW: &str = "7a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d";
const NOTION_NEW_ROW: &str = "3c4d5e6f-7a8b-4c9d-8e0f-1a2b3c4d5e6f";
const NOTION_MISSING_PAGE: &str = "1b2c3d4e-5f6a-4b7c-8d9e-0f1a2b3c4d5e";
const NOTION_DATABASE: &str = "0f1e2d3c-4b5a-4968-8776-5a4b3c2d1e0f";

/// One connector's write tools as this suite drives them: the handler, its
/// packaged Extension, the variable its credential is injected as, the
/// executor's value of it, and valid arguments for each write tool.
struct WriteConnector {
    handler: &'static str,
    extension: &'static str,
    credential_env: &'static str,
    executor_token: &'static str,
    valid_arguments: fn(&str) -> Value,
}

/// The connectors whose write tier is built. Later slices add theirs.
const WRITE_CONNECTORS: &[WriteConnector] = &[WriteConnector {
    handler: "notion",
    extension: "notion-knowledge",
    credential_env: notion::CREDENTIAL_ENV,
    executor_token: NOTION_WRITE_TOKEN,
    valid_arguments: |tool| match tool {
        "notion.pages.update" => notion_update_arguments(),
        "notion.databases.create_row" => notion_row_arguments(),
        other => panic!("no arguments for {other}"),
    },
}];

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
        if connector.handler == "notion" {
            assert_eq!(write, notion::WRITE_TOOLS);
            assert_eq!(
                manifest_idempotent_tools(connector.extension),
                notion::IDEMPOTENT_WRITE_TOOLS,
                "the handler's idempotent writes are the manifest's"
            );
        }
        let env = [(connector.credential_env, connector.executor_token)];
        for mode in ["read-only", "write-gated"] {
            let mut session = Session::start(
                SUITE,
                &format!("modes-{}-{mode}", connector.handler),
                &[connector.handler, "--mode", mode],
                FixtureSet::default(),
                &env,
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
                &env,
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
