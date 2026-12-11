// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `ah-mcp-connector` binary as an MCP client sees it: real stdio round
//! trips through the built executable (`specs/Department-SaaS-Connectors.md`
//! § The connector server, milestone M4).
//!
//! What is a stand-in, and why: the connector served is the `fixture`
//! connector of `ah_mcp_connector::test_support`, compiled into the binary
//! only in builds with the `test-hooks` feature (this crate's tests). No real
//! connector exists yet (the handlers are M4-M6 deliverables), and the claims
//! here are about the framework — framing, lifecycle answers, dispatch, error
//! mapping and the command line — which any handler exercises. Nothing else
//! is mocked: the process, its pipes and its exit status are real.

mod common;

use common::{Connector, TestLog};
use serde_json::{Value, json};

const SUITE: &str = "stdio_server";

/// (arguments, environment, expected exit status, expected stderr text)
type CommandLineCase = (
    &'static [&'static str],
    &'static [(&'static str, &'static str)],
    i32,
    &'static str,
);

fn request(id: u64, method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
}

fn error_code(answer: &Value) -> i64 {
    answer["error"]["code"]
        .as_i64()
        .unwrap_or_else(|| panic!("not an error answer: {answer}"))
}

#[tokio::test]
async fn stdio_initialize_list_and_call_round_trip_through_the_binary() {
    let mut log = TestLog::new(SUITE, "round_trip");
    let mut connector = Connector::start(&["fixture", "--mode", "read-only"], &[]);

    let init = connector
        .request(
            &request(
                1,
                "initialize",
                json!({
                    "protocolVersion": "2025-06-18",
                    "capabilities": {},
                    "clientInfo": {"name": "test", "version": "0"}
                }),
            ),
            &mut log,
        )
        .await;
    assert_eq!(init["id"], 1);
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(init["result"]["serverInfo"]["name"], "ah-mcp-connector");
    assert!(
        init["result"]["capabilities"]["tools"].is_object(),
        "{init}"
    );

    // A notification gets no answer: the next line read is the list's.
    connector
        .send(
            &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
            &mut log,
        )
        .await;
    let list = connector.request(&request(2, "tools/list", json!({})), &mut log).await;
    assert_eq!(list["id"], 2);
    let tools = list["result"]["tools"].as_array().expect("a tools array");
    let names: Vec<&str> = tools.iter().map(|tool| tool["name"].as_str().unwrap()).collect();
    assert_eq!(
        names,
        [
            "fixture.echo",
            "fixture.http_get",
            "fixture.fail",
            "fixture.strict"
        ]
    );
    let http_get = &tools[1];
    assert_eq!(http_get["inputSchema"]["type"], "object");
    assert_eq!(http_get["inputSchema"]["required"], json!(["path"]));
    assert!(
        list["result"].get("nextCursor").is_none(),
        "one page: {list}"
    );

    let echo = connector
        .request(
            &request(
                3,
                "tools/call",
                json!({"name": "fixture.echo", "arguments": {"a": [1, 2]}}),
            ),
            &mut log,
        )
        .await;
    assert_eq!(echo["result"]["isError"], false);
    assert_eq!(
        echo["result"]["structuredContent"],
        json!({"mode": "read-only", "arguments": {"a": [1, 2]}})
    );
    let text: Value = serde_json::from_str(echo["result"]["content"][0]["text"].as_str().unwrap())
        .expect("text is JSON");
    assert_eq!(text, echo["result"]["structuredContent"]);

    // Arguments may be omitted.
    let bare = connector
        .request(
            &request(4, "tools/call", json!({"name": "fixture.echo"})),
            &mut log,
        )
        .await;
    assert_eq!(bare["result"]["structuredContent"]["arguments"], json!({}));

    // A tool failure is a result the model sees, not a protocol error.
    let failed = connector
        .request(
            &request(5, "tools/call", json!({"name": "fixture.fail"})),
            &mut log,
        )
        .await;
    assert_eq!(failed["result"]["isError"], true);
    assert_eq!(
        failed["result"]["structuredContent"]["details"],
        json!({"status": 402})
    );
    assert!(failed.get("error").is_none());

    // Invalid arguments and an unknown tool are protocol errors (-32602).
    let strict = connector
        .request(
            &request(
                6,
                "tools/call",
                json!({"name": "fixture.strict", "arguments": {"count": "3"}}),
            ),
            &mut log,
        )
        .await;
    assert_eq!(error_code(&strict), -32602);
    assert_eq!(strict["id"], 6);
    let ok = connector
        .request(
            &request(
                7,
                "tools/call",
                json!({"name": "fixture.strict", "arguments": {"count": 3}}),
            ),
            &mut log,
        )
        .await;
    assert_eq!(ok["result"]["structuredContent"], json!({"count": 3}));
    let unknown = connector
        .request(
            &request(8, "tools/call", json!({"name": "stripe.payouts.create"})),
            &mut log,
        )
        .await;
    assert_eq!(error_code(&unknown), -32602);

    // ping, a string id, and version negotiation for a revision we do not speak.
    let ping = connector
        .request(
            &json!({"jsonrpc": "2.0", "id": "p-1", "method": "ping"}),
            &mut log,
        )
        .await;
    assert_eq!(ping, json!({"jsonrpc": "2.0", "id": "p-1", "result": {}}));
    let future = connector
        .request(
            &request(9, "initialize", json!({"protocolVersion": "2099-01-01"})),
            &mut log,
        )
        .await;
    assert_eq!(
        future["result"]["protocolVersion"],
        ah_mcp_connector::SUPPORTED_PROTOCOL_VERSIONS[0]
    );

    let (code, rest, _) = connector.finish(&mut log).await;
    assert_eq!(code, Some(0), "a closed stdin is a clean exit");
    assert!(rest.is_empty(), "nothing unsolicited on stdout: {rest}");
}

#[tokio::test]
async fn malformed_json_rpc_is_answered_and_the_server_keeps_serving() {
    let mut log = TestLog::new(SUITE, "malformed");
    let mut connector = Connector::start(&["fixture", "--mode", "write-gated"], &[]);

    // (input line, expected error code, expected id)
    let cases: Vec<(Vec<u8>, i64, Value)> = vec![
        (b"{not json".to_vec(), -32700, Value::Null),
        (b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"".to_vec(), -32700, Value::Null),
        (vec![b'{', b'"', 0xff, 0xfe, b'"', b':', b'1', b'}'], -32700, Value::Null),
        (b"[]".to_vec(), -32600, Value::Null),
        (b"[{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}]".to_vec(), -32600, Value::Null),
        (b"42".to_vec(), -32600, Value::Null),
        (b"\"ping\"".to_vec(), -32600, Value::Null),
        (b"{\"id\":2,\"method\":\"ping\"}".to_vec(), -32600, json!(2)),
        (b"{\"jsonrpc\":\"1.0\",\"id\":3,\"method\":\"ping\"}".to_vec(), -32600, json!(3)),
        (b"{\"jsonrpc\":\"2.0\",\"id\":{\"x\":1},\"method\":\"ping\"}".to_vec(), -32600, Value::Null),
        (b"{\"jsonrpc\":\"2.0\",\"id\":null,\"method\":\"ping\"}".to_vec(), -32600, Value::Null),
        (b"{\"jsonrpc\":\"2.0\",\"id\":true,\"method\":\"ping\"}".to_vec(), -32600, Value::Null),
        (b"{\"jsonrpc\":\"2.0\",\"id\":4,\"method\":7}".to_vec(), -32600, json!(4)),
        (b"{\"jsonrpc\":\"2.0\",\"id\":5}".to_vec(), -32600, json!(5)),
        (b"{\"jsonrpc\":\"2.0\",\"id\":6,\"method\":\"resources/list\"}".to_vec(), -32601, json!(6)),
        (b"{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"tools/call\",\"params\":[1]}".to_vec(), -32602, json!(7)),
        (
            b"{\"jsonrpc\":\"2.0\",\"id\":8,\"method\":\"tools/call\",\"params\":{\"name\":\"fixture.echo\",\"arguments\":[1]}}"
                .to_vec(),
            -32602,
            json!(8),
        ),
        (b"{\"jsonrpc\":\"2.0\",\"id\":9,\"method\":\"tools/call\",\"params\":{\"name\":3}}".to_vec(), -32602, json!(9)),
        (b"{\"jsonrpc\":\"2.0\",\"id\":10,\"method\":\"tools/call\",\"params\":{}}".to_vec(), -32602, json!(10)),
        (
            b"{\"jsonrpc\":\"2.0\",\"id\":11,\"method\":\"tools/list\",\"params\":{\"cursor\":\"x\"}}".to_vec(),
            -32602,
            json!(11),
        ),
    ];
    for (index, (line, code, id)) in cases.into_iter().enumerate() {
        let mut bytes = line.clone();
        bytes.push(b'\n');
        connector.write_raw(&bytes, &mut log).await;
        let answer = connector.answer(&mut log).await;
        assert_eq!(answer["jsonrpc"], "2.0", "case {index}: {answer}");
        assert_eq!(
            error_code(&answer),
            code,
            "case {index} ({}): {answer}",
            String::from_utf8_lossy(&line)
        );
        assert_eq!(answer["id"], id, "case {index}: {answer}");
    }

    // Lines that get no answer: each is followed by a ping whose answer must
    // be the very next line.
    let silent: [&[u8]; 5] = [
        b"",
        b"   \t",
        b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/cancelled\",\"params\":{\"requestId\":1}}",
        b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/unknown\"}",
        b"{\"jsonrpc\":\"2.0\",\"id\":99,\"result\":{}}",
    ];
    for (index, line) in silent.iter().enumerate() {
        let mut bytes = line.to_vec();
        bytes.push(b'\n');
        connector.write_raw(&bytes, &mut log).await;
        let id = 1000 + index as u64;
        let answer = connector.request(&request(id, "ping", json!({})), &mut log).await;
        assert_eq!(
            answer,
            json!({"jsonrpc": "2.0", "id": id, "result": {}}),
            "silent case {index}"
        );
    }

    // A line over the limit is refused without being buffered whole, and the
    // next line is served.
    let mut huge = vec![b'a'; ah_mcp_connector::MAX_MESSAGE_BYTES + 1];
    huge.push(b'\n');
    let stdin_note = format!("<{} bytes of 'a'>\n", huge.len() - 1);
    log.note(&format!(">> {}", stdin_note.trim_end()));
    connector.write_raw_unlogged(&huge).await;
    let answer = connector.answer(&mut log).await;
    assert_eq!(error_code(&answer), -32600);
    assert_eq!(answer["id"], Value::Null);
    let after = connector.request(&request(2000, "ping", json!({})), &mut log).await;
    assert_eq!(after["id"], 2000);

    // A CRLF-terminated line and a final line without a newline are served.
    connector
        .write_raw(
            b"{\"jsonrpc\":\"2.0\",\"id\":3000,\"method\":\"ping\"}\r\n",
            &mut log,
        )
        .await;
    assert_eq!(connector.answer(&mut log).await["id"], 3000);
    connector
        .write_raw(
            b"{\"jsonrpc\":\"2.0\",\"id\":3001,\"method\":\"ping\"}",
            &mut log,
        )
        .await;
    let (code, rest, _) = connector.finish(&mut log).await;
    assert_eq!(code, Some(0));
    let last: Value = serde_json::from_str(rest.trim()).expect("the unterminated line is answered");
    assert_eq!(last["id"], 3001);
}

#[tokio::test]
async fn the_binary_refuses_bad_command_lines_and_unknown_connectors_without_writing_to_stdout() {
    let mut log = TestLog::new(SUITE, "command_line");
    let cases: [CommandLineCase; 8] = [
        (&[], &[], 2, "no connector named"),
        (&["fixture"], &[], 2, "`--mode` is required"),
        (
            &["fixture", "--mode", "admin"],
            &[],
            2,
            "unknown access mode",
        ),
        (
            &[
                "fixture",
                "--mode",
                "read-only",
                "--api-base",
                "http://127.0.0.1:9",
            ],
            &[],
            2,
            "unknown option",
        ),
        (
            &["fixture", "--mode", "read-only", "extra"],
            &[],
            2,
            "unexpected argument",
        ),
        // A connector this build does not serve (no built-in connector is
        // called `netsuite`); the error lists what the test build serves: the
        // finance, marketing and legal connectors and the fixture.
        (
            &["netsuite", "--mode", "write-gated"],
            &[],
            2,
            "unknown connector `netsuite`; this build serves: stripe, quickbooks, xero, mercury-brex, \
             hubspot, salesforce, google-analytics, cms-social, google-workspace, notion, \
             docusign-pandadoc, fixture",
        ),
        (
            &["fixture", "--mode", "read-only"],
            &[("HTTPS_PROXY", "socks5://127.0.0.1:1080")],
            1,
            "HTTPS_PROXY",
        ),
        (
            &["fixture", "--mode", "read-only"],
            &[("SSL_CERT_FILE", "/nonexistent/ca.pem")],
            1,
            "CA bundle",
        ),
    ];
    for (args, env, expected_code, message) in cases {
        let connector = Connector::start(args, env);
        let (code, stdout, stderr) = connector.finish(&mut log).await;
        assert_eq!(code, Some(expected_code), "{args:?} {env:?}: {stderr}");
        assert!(
            stdout.is_empty(),
            "{args:?}: stdout must stay protocol-only: {stdout}"
        );
        assert!(
            stderr.contains(message),
            "{args:?}: stderr `{stderr}` lacks `{message}`"
        );
    }
}

/// The message line limit the spec documents: 16 MiB, the gateway's limit
/// (`specs/Department-SaaS-Connectors.md` § The connector server,
/// "Protocol"). Written out rather than taken from the crate, so that the
/// tests below check the documented value and not whatever the crate holds.
const DOCUMENTED_MESSAGE_LIMIT: usize = 16 * 1024 * 1024;

/// A message line of exactly the documented 16 MiB is served: only a line
/// *over* the gateway's limit is refused (`specs/Department-SaaS-Connectors.md`
/// § The connector server, "Protocol"), and the crate exports that limit as
/// [`ah_mcp_connector::MAX_MESSAGE_BYTES`]. The line reaches the server in the
/// many reads a pipe delivers, and a request padded with JSON whitespace up to
/// the limit is answered as the request it is.
#[tokio::test]
async fn a_message_of_exactly_the_limit_is_answered() {
    let mut log = TestLog::new(SUITE, "exact_limit");
    assert_eq!(
        ah_mcp_connector::MAX_MESSAGE_BYTES,
        DOCUMENTED_MESSAGE_LIMIT,
        "the exported limit is the documented 16 MiB"
    );
    let mut connector = Connector::start(&["fixture", "--mode", "read-only"], &[]);
    let mut line = serde_json::to_vec(&request(1, "ping", json!({}))).expect("serialize");
    line.resize(DOCUMENTED_MESSAGE_LIMIT, b' ');
    line.push(b'\n');
    log.note(&format!(
        ">> <a ping padded with spaces to {DOCUMENTED_MESSAGE_LIMIT} bytes>"
    ));
    connector.write_raw_unlogged(&line).await;
    let answer = connector.answer(&mut log).await;
    assert_eq!(answer, json!({"jsonrpc": "2.0", "id": 1, "result": {}}));
    let (code, rest, _) = connector.finish(&mut log).await;
    assert_eq!(code, Some(0), "a closed stdin is a clean exit");
    assert!(rest.is_empty(), "nothing unsolicited on stdout: {rest}");
}

/// The error codes the crate exports for in-process callers are JSON-RPC
/// 2.0's reserved values (<https://www.jsonrpc.org/specification#error_object>),
/// the ones the binary answers with above.
#[test]
fn the_exported_error_codes_are_the_json_rpc_reserved_values() {
    use ah_mcp_connector::jsonrpc;
    assert_eq!(jsonrpc::PARSE_ERROR, -32700);
    assert_eq!(jsonrpc::INVALID_REQUEST, -32600);
    assert_eq!(jsonrpc::METHOD_NOT_FOUND, -32601);
    assert_eq!(jsonrpc::INVALID_PARAMS, -32602);
    assert_eq!(jsonrpc::INTERNAL_ERROR, -32603);
}

/// Every connector the build serves names itself as it was started
/// (`ConnectorHandler::connector`: "the connector name the binary is started
/// with, also used in `serverInfo`"), so a client can tell which connector
/// answered its `initialize`.
#[tokio::test]
async fn each_connector_names_itself_in_server_info() {
    let mut log = TestLog::new(SUITE, "server_info");
    for name in ah_mcp_connector::registry::connector_names() {
        let mut connector = Connector::start(&[name, "--mode", "read-only"], &[]);
        let init = connector
            .request(
                &request(
                    1,
                    "initialize",
                    json!({
                        "protocolVersion": "2025-06-18",
                        "capabilities": {},
                        "clientInfo": {"name": "test", "version": "0"}
                    }),
                ),
                &mut log,
            )
            .await;
        assert_eq!(
            init["result"]["serverInfo"]["name"], "ah-mcp-connector",
            "{name}: {init}"
        );
        assert_eq!(
            init["result"]["serverInfo"]["title"],
            format!("Agent Harbor {name} connector"),
            "{name}: {init}"
        );
        let (code, rest, _) = connector.finish(&mut log).await;
        assert_eq!(code, Some(0), "{name}: a closed stdin is a clean exit");
        assert!(
            rest.is_empty(),
            "{name}: nothing unsolicited on stdout: {rest}"
        );
    }
}
