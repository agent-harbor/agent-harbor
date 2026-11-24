// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Performing a registered integration action's outward HTTP effect, and
//! classifying what its outcome proves (`specs/Graph-Workflows.md` §"Lowering
//! and durable execution", milestone GW2).
//!
//! The one distinction that matters is whether the effect may have happened:
//!
//! - **Answered** — a response arrived. The receiver decided, and its status
//!   says how; the effect's outcome is known.
//! - **Not sent** — the connection was never made (refused, unresolvable,
//!   TLS failed before the request went out). Nothing happened.
//! - **Ambiguous** — the request may have reached the receiver but no answer
//!   came back (a timeout, a reset mid-exchange). The effect may or may not
//!   have happened, and only what the registration declares — an idempotency
//!   key the receiver honours, or a reconciliation lookup — can tell.
//!
//! The caller ([`crate::handlers::operations`]) owns the durable claim, the
//! receipts and the decision; this module only talks HTTP. It never follows a
//! redirect: the registered URL is the only place an effect may go, and a
//! redirect would carry the payload somewhere the operator never registered.

use std::time::Duration;

use serde_json::{Value, json};

use crate::operation_registry::{IDEMPOTENCY_KEY_PLACEHOLDER, RegisteredIntegrationAction};

/// What sending an integration action's request proved.
#[derive(Debug, Clone, PartialEq)]
pub enum SendOutcome {
    /// The receiver answered with `status`. `body` is the parsed response
    /// (JSON when it parses, its text otherwise), or why it could not be read.
    Answered {
        status: u16,
        body: Result<Value, String>,
    },
    /// The request never reached the receiver; nothing happened.
    NotSent(String),
    /// The request may have reached the receiver, but no answer came back.
    Ambiguous(String),
}

/// What a reconciliation lookup said about an effect whose outcome was
/// unknown.
#[derive(Debug, Clone, PartialEq)]
pub enum LookupOutcome {
    /// `200`: the effect happened; `body` is what the lookup returned.
    Performed { body: Value },
    /// `404`: the receiver has no record of the effect.
    NotPerformed,
    /// Anything else, including no answer: still unknown.
    Unknown(String),
}

/// The result of an answered effect, as an operation records it.
pub fn result_value(status: u16, body: &Value) -> Value {
    json!({ "status": status, "body": body })
}

fn client(timeout: Duration) -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(timeout)
        .connect_timeout(timeout.min(Duration::from_secs(10)))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|err| format!("build HTTP client: {err}"))
}

/// The bearer token the registration names, read from the server's
/// environment at the moment of use. A named variable that is unset is a
/// refusal to send rather than an unauthenticated request.
fn bearer_token(action: &RegisteredIntegrationAction) -> Result<Option<String>, String> {
    let Some(variable) = action.bearer_token_env.as_deref() else {
        return Ok(None);
    };
    // Through `server_secrets::var`: a daemon took its secrets out of its
    // environment at start-up, and the named variable is usually one.
    match ah_proc_contain::server_secrets::var(variable) {
        Ok(token) if !token.is_empty() => Ok(Some(token)),
        _ => Err(format!(
            "the action's credential variable {variable} is not set in the server's environment"
        )),
    }
}

/// Read at most `limit` bytes of a response body.
async fn read_limited(mut response: reqwest::Response, limit: usize) -> Result<Vec<u8>, String> {
    let mut body = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                if body.len() + chunk.len() > limit {
                    return Err(format!(
                        "the response body exceeds the action's {limit}-byte limit"
                    ));
                }
                body.extend_from_slice(&chunk);
            }
            Ok(None) => return Ok(body),
            Err(err) => return Err(format!("the response body could not be read: {err}")),
        }
    }
}

fn parse_body(bytes: &[u8]) -> Value {
    if bytes.is_empty() {
        return Value::Null;
    }
    serde_json::from_slice(bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(bytes).into_owned()))
}

/// Classify a transport error by whether the request can have reached the
/// receiver. A connection that was never established sent nothing; anything
/// after that (a timeout waiting for the answer, a reset mid-exchange) may
/// have delivered the request.
fn classify_transport_error(err: &reqwest::Error) -> SendOutcome {
    if err.is_builder() || (err.is_connect() && !err.is_timeout()) {
        SendOutcome::NotSent(format!("the request was not sent: {err}"))
    } else {
        SendOutcome::Ambiguous(format!(
            "the request may have been delivered, but no answer came back: {err}"
        ))
    }
}

/// Send the action's request with `input` as its JSON body, carrying
/// `idempotency_key` in the registered idempotency-key header (when declared).
pub async fn send(
    action: &RegisteredIntegrationAction,
    input: &Value,
    idempotency_key: &str,
    timeout: Duration,
) -> SendOutcome {
    let client = match client(timeout) {
        Ok(client) => client,
        Err(err) => return SendOutcome::NotSent(err),
    };
    let token = match bearer_token(action) {
        Ok(token) => token,
        Err(err) => return SendOutcome::NotSent(err),
    };
    let method = reqwest::Method::from_bytes(action.method.as_str().as_bytes())
        .unwrap_or(reqwest::Method::POST);
    let mut request = client.request(method, action.url.clone()).json(input);
    for (name, value) in &action.headers {
        request = request.header(name, value);
    }
    if let Some(header) = action.idempotency_key_header.as_deref() {
        request = request.header(header, idempotency_key);
    }
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    match request.send().await {
        Ok(response) => {
            let status = response.status().as_u16();
            let body = read_limited(response, action.max_response_bytes)
                .await
                .map(|bytes| parse_body(&bytes));
            SendOutcome::Answered { status, body }
        }
        Err(err) => classify_transport_error(&err),
    }
}

/// Ask the registered reconciliation URL whether the effect keyed by
/// `idempotency_key` happened. `None` when the action declares no lookup.
pub async fn lookup(
    action: &RegisteredIntegrationAction,
    idempotency_key: &str,
    timeout: Duration,
) -> Option<LookupOutcome> {
    let template = action.reconcile_url.as_deref()?;
    let url = template.replace(
        IDEMPOTENCY_KEY_PLACEHOLDER,
        &urlencoding::encode(idempotency_key),
    );
    let client = match client(timeout) {
        Ok(client) => client,
        Err(err) => return Some(LookupOutcome::Unknown(err)),
    };
    let token = match bearer_token(action) {
        Ok(token) => token,
        Err(err) => return Some(LookupOutcome::Unknown(err)),
    };
    let mut request = client.get(&url);
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    Some(match request.send().await {
        Ok(response) if response.status().as_u16() == 200 => {
            match read_limited(response, action.max_response_bytes).await {
                Ok(bytes) => LookupOutcome::Performed {
                    body: parse_body(&bytes),
                },
                Err(err) => LookupOutcome::Unknown(err),
            }
        }
        Ok(response) if response.status().as_u16() == 404 => LookupOutcome::NotPerformed,
        Ok(response) => LookupOutcome::Unknown(format!(
            "the reconciliation lookup answered {}",
            response.status()
        )),
        Err(err) => LookupOutcome::Unknown(format!("the reconciliation lookup failed: {err}")),
    })
}

// ---------------------------------------------------------------------------
// The stdio connector effect (Department SaaS Connectors M7e)
// ---------------------------------------------------------------------------

/// What one approved call against a connector's stdio MCP server proved
/// (`specs/Department-SaaS-Connectors.md` § "Approval Proposals", "The stdio
/// executor"). The same distinction as [`SendOutcome`], drawn at the moment
/// the call was written whole to the server's input.
#[derive(Debug, Clone, PartialEq)]
pub enum StdioCallOutcome {
    /// The server answered the call: its JSON-RPC response.
    Answered { response: Value },
    /// The server never received the call whole: it did not start, did not
    /// answer `initialize`, or closed its input before the call was written.
    /// Nothing happened.
    NotSent(String),
    /// The call was written whole, and the server exited, closed its output
    /// or went quiet before answering. The effect may or may not have
    /// happened.
    Ambiguous(String),
}

/// The longest line the executor reads from a connector's server: an answer
/// longer than this is no answer.
pub const STDIO_MAX_LINE_BYTES: usize = 16 * 1024 * 1024;

/// The JSON-RPC id of the executor's `initialize` request; the call itself
/// carries the proposal id.
const INITIALIZE_ID: &str = "ah-approved-call-initialize";

/// The MCP protocol revision the executor speaks
/// (<https://modelcontextprotocol.io/specification/2025-06-18/basic/lifecycle>).
const MCP_PROTOCOL_VERSION: &str = "2025-06-18";

/// Read one `\n`-terminated line of at most `limit` bytes into `line`.
/// `Ok(false)` at end of input before any byte of a line.
async fn read_bounded_line<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    line: &mut Vec<u8>,
    limit: usize,
) -> std::io::Result<bool> {
    use tokio::io::AsyncBufReadExt as _;
    line.clear();
    loop {
        let buffer = reader.fill_buf().await?;
        if buffer.is_empty() {
            return Ok(!line.is_empty());
        }
        let (taken, done) = match buffer.iter().position(|byte| *byte == b'\n') {
            Some(end) => (end + 1, true),
            None => (buffer.len(), false),
        };
        if line.len() + taken > limit {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("a line from the connector's server exceeds {limit} bytes"),
            ));
        }
        line.extend_from_slice(&buffer[..taken]);
        reader.consume(taken);
        if done {
            return Ok(true);
        }
    }
}

/// Read the server's output until the JSON-RPC response whose `id` is `id`,
/// skipping notifications, the server's own requests and lines that are not
/// JSON. `Err` says why no response came: the output ended, or a line could
/// not be read.
async fn read_response<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    id: &Value,
) -> Result<Value, String> {
    let mut line = Vec::new();
    loop {
        match read_bounded_line(reader, &mut line, STDIO_MAX_LINE_BYTES).await {
            Ok(false) => return Err("its output ended".to_string()),
            Ok(true) => {}
            Err(err) => return Err(format!("its output could not be read: {err}")),
        }
        let Ok(message) = serde_json::from_slice::<Value>(&line) else {
            continue;
        };
        if message.get("id") == Some(id) && message.get("method").is_none() {
            return Ok(message);
        }
    }
}

async fn write_message<W: tokio::io::AsyncWrite + Unpin>(
    writer: &mut W,
    message: &Value,
) -> std::io::Result<()> {
    use tokio::io::AsyncWriteExt as _;
    let mut bytes = serde_json::to_vec(message).map_err(std::io::Error::other)?;
    bytes.push(b'\n');
    writer.write_all(&bytes).await?;
    writer.flush().await
}

/// Perform one approved call against a connector's stdio MCP server started
/// by `command`: `initialize` (answered within `start_timeout`), then the
/// `tools/call` request `call` (answered within `answer_timeout`), over the
/// command's standard input and output. `command`'s standard streams are
/// replaced (its stderr goes to `stderr`); it is killed when the exchange
/// ends, however it ends.
///
/// The outcome is drawn at the moment the call was written whole: before it,
/// nothing the server does can have acted on the call ([`StdioCallOutcome::NotSent`]);
/// after it, only an answer settles it ([`StdioCallOutcome::Ambiguous`]
/// otherwise). The call's `id` names its answer.
pub async fn call_stdio_connector(
    command: std::process::Command,
    stderr: std::process::Stdio,
    call: &Value,
    start_timeout: Duration,
    answer_timeout: Duration,
) -> StdioCallOutcome {
    let mut command = tokio::process::Command::from(command);
    command
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(stderr)
        .kill_on_drop(true);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(err) => {
            return StdioCallOutcome::NotSent(format!(
                "the connector's server could not be started: {err}"
            ));
        }
    };
    let (Some(mut input), Some(output)) = (child.stdin.take(), child.stdout.take()) else {
        return StdioCallOutcome::NotSent(
            "the connector's server was started without its standard streams".to_string(),
        );
    };
    let mut output = tokio::io::BufReader::new(output);
    let outcome = exchange(&mut input, &mut output, call, start_timeout, answer_timeout).await;
    // The exchange is over: close the server's input and give it a moment to
    // exit on its own; then end it.
    drop(input);
    if tokio::time::timeout(STDIO_EXIT_GRACE, child.wait()).await.is_err() {
        stop_connector_call(&mut child).await;
    }
    outcome
}

/// How long a connector's server is given to exit after its input is closed,
/// and then again after it is asked to stop.
const STDIO_EXIT_GRACE: Duration = Duration::from_secs(5);

/// End the command of a call that did not exit when its input was closed (a
/// server that went quiet past the answer timeout, or one that ignores the
/// end of its input).
///
/// The command (`ah extensions connector-call`) is asked with `SIGTERM`
/// first, and killed only if it is still there after [`STDIO_EXIT_GRACE`]:
/// it may have relaunched itself into a delegated cgroup scope, and only a
/// stop signal is passed on to that scope and ends the sandbox and the call's
/// broker with it. A `SIGKILL` ends only the outer process, and would leave
/// the connector's server running, with its broker still releasing the
/// executor credential, until the server exits by itself.
async fn stop_connector_call(child: &mut tokio::process::Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id().and_then(|pid| libc::pid_t::try_from(pid).ok()) {
        // SAFETY: `kill` takes no pointers; `pid` is this child's, not yet
        // reaped (`child.wait()` has not returned), so it names no other
        // process.
        let sent = unsafe { libc::kill(pid, libc::SIGTERM) } == 0;
        if sent && tokio::time::timeout(STDIO_EXIT_GRACE, child.wait()).await.is_ok() {
            return;
        }
    }
    let _ = child.kill().await;
}

async fn exchange<W, R>(
    input: &mut W,
    output: &mut R,
    call: &Value,
    start_timeout: Duration,
    answer_timeout: Duration,
) -> StdioCallOutcome
where
    W: tokio::io::AsyncWrite + Unpin,
    R: tokio::io::AsyncBufRead + Unpin,
{
    let initialize = json!({
        "jsonrpc": "2.0",
        "id": INITIALIZE_ID,
        "method": "initialize",
        "params": {
            "protocolVersion": MCP_PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": { "name": "agent-harbor-approved-call", "version": env!("CARGO_PKG_VERSION") },
        },
    });
    if let Err(err) = write_message(input, &initialize).await {
        return StdioCallOutcome::NotSent(format!(
            "the connector's server did not take the initialize request: {err}"
        ));
    }
    let initialized = tokio::time::timeout(
        start_timeout,
        read_response(output, &Value::String(INITIALIZE_ID.to_string())),
    )
    .await;
    match initialized {
        Err(_) => {
            return StdioCallOutcome::NotSent(format!(
                "the connector's server did not answer initialize within {}s",
                start_timeout.as_secs()
            ));
        }
        Ok(Err(why)) => {
            return StdioCallOutcome::NotSent(format!(
                "the connector's server did not answer initialize: {why}"
            ));
        }
        Ok(Ok(answer)) if answer.get("error").is_some_and(|error| !error.is_null()) => {
            return StdioCallOutcome::NotSent(format!(
                "the connector's server refused initialize: {}",
                answer["error"]
            ));
        }
        Ok(Ok(_)) => {}
    }
    // The notification and the call go out in one write: until it completes
    // the server cannot have read the call whole.
    let mut bytes = Vec::new();
    for message in [
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        call.clone(),
    ] {
        match serde_json::to_vec(&message) {
            Ok(encoded) => bytes.extend_from_slice(&encoded),
            Err(err) => {
                return StdioCallOutcome::NotSent(format!("the call could not be encoded: {err}"));
            }
        }
        bytes.push(b'\n');
    }
    {
        use tokio::io::AsyncWriteExt as _;
        let written = async {
            input.write_all(&bytes).await?;
            input.flush().await
        }
        .await;
        if let Err(err) = written {
            return StdioCallOutcome::NotSent(format!(
                "the connector's server closed its input before the call was written whole: {err}"
            ));
        }
    }
    let id = call.get("id").cloned().unwrap_or(Value::Null);
    match tokio::time::timeout(answer_timeout, read_response(output, &id)).await {
        Ok(Ok(response)) => StdioCallOutcome::Answered { response },
        Ok(Err(why)) => StdioCallOutcome::Ambiguous(format!(
            "the call was written to the connector's server, and no answer came back: {why}"
        )),
        Err(_) => StdioCallOutcome::Ambiguous(format!(
            "the call was written to the connector's server, and it did not answer within {}s",
            answer_timeout.as_secs()
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::operation_registry::{ActionMethod, DEFAULT_MAX_RESPONSE_BYTES};
    use std::collections::BTreeMap;

    fn action(url: &str) -> RegisteredIntegrationAction {
        RegisteredIntegrationAction {
            url: url::Url::parse(url).unwrap(),
            method: ActionMethod::Post,
            headers: BTreeMap::new(),
            bearer_token_env: None,
            idempotency_key_header: Some("Idempotency-Key".into()),
            idempotent: true,
            reconcile_url: None,
            timeout: Duration::from_secs(5),
            max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
            description: None,
            input_schema: None,
            output_schema: None,
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_refused_connection_sent_nothing() {
        // Bind and drop: nothing listens on the port afterwards.
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let outcome = send(
            &action(&format!("http://127.0.0.1:{port}/hook")),
            &json!({}),
            "op_x",
            Duration::from_secs(2),
        )
        .await;
        assert!(matches!(outcome, SendOutcome::NotSent(_)), "{outcome:?}");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_accepted_connection_that_never_answers_is_ambiguous() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        // Accept, read, never answer.
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            tokio::time::sleep(Duration::from_secs(5)).await;
            drop(socket);
        });
        let outcome = send(
            &action(&format!("http://127.0.0.1:{port}/hook")),
            &json!({"a": 1}),
            "op_x",
            Duration::from_millis(500),
        )
        .await;
        server.abort();
        assert!(matches!(outcome, SendOutcome::Ambiguous(_)), "{outcome:?}");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_named_but_unset_credential_refuses_to_send() {
        let mut action = action("http://127.0.0.1:9/hook");
        action.bearer_token_env = Some("AH_GW2_UNSET_CREDENTIAL_VARIABLE_FOR_TEST".into());
        let outcome = send(&action, &json!({}), "op_x", Duration::from_secs(1)).await;
        assert!(
            matches!(&outcome, SendOutcome::NotSent(reason) if reason.contains("not set")),
            "{outcome:?}"
        );
    }

    /// A stand-in stdio server: `sh -c <script>`. The claims are the
    /// executor's classification of what a server did, which only a process
    /// that really reads, answers and exits can show.
    #[cfg(unix)]
    fn stdio_server(script: &str) -> std::process::Command {
        let mut command = std::process::Command::new("sh");
        command.arg("-c").arg(script);
        command
    }

    #[cfg(unix)]
    async fn call_stand_in(script: &str) -> StdioCallOutcome {
        let call = ah_extensions::approved_call::tool_call_request(
            "prop_X",
            "ledger.refunds.create",
            &json!({"amount_usd": 5}),
        );
        call_stdio_connector(
            stdio_server(script),
            std::process::Stdio::null(),
            &call,
            Duration::from_secs(10),
            Duration::from_secs(2),
        )
        .await
    }

    /// Answers `initialize`, then the call (a notification and a stray line
    /// first, which are skipped).
    #[cfg(unix)]
    const ANSWERING: &str = r#"read init
printf '%s\n' '{"jsonrpc":"2.0","id":"ah-approved-call-initialize","result":{}}'
read note; read call
printf 'not json\n{"jsonrpc":"2.0","method":"notifications/progress"}\n'
printf '%s\n' '{"jsonrpc":"2.0","id":"prop_X","result":{"content":[],"isError":false}}'
"#;

    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_stdio_server_that_answers_the_call_answered_it() {
        let outcome = call_stand_in(ANSWERING).await;
        assert_eq!(
            outcome,
            StdioCallOutcome::Answered {
                response: json!({"jsonrpc":"2.0","id":"prop_X","result":{"content":[],"isError":false}})
            }
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_stdio_server_that_never_answers_initialize_received_nothing() {
        for script in [
            "exit 0",
            "read init; exit 3",
            r#"read init; printf '%s\n' '{"jsonrpc":"2.0","id":"ah-approved-call-initialize","error":{"code":-1,"message":"no"}}'; cat >/dev/null"#,
        ] {
            let outcome = call_stand_in(script).await;
            assert!(
                matches!(outcome, StdioCallOutcome::NotSent(_)),
                "{script}: {outcome:?}"
            );
        }
        let unstartable = call_stdio_connector(
            std::process::Command::new("/nonexistent/ah-approved-call-stand-in"),
            std::process::Stdio::null(),
            &json!({"id": "prop_X"}),
            Duration::from_secs(2),
            Duration::from_secs(2),
        )
        .await;
        assert!(
            matches!(unstartable, StdioCallOutcome::NotSent(_)),
            "{unstartable:?}"
        );
    }

    /// A server that ignores the end of its input is asked to stop
    /// (`SIGTERM`, which `ah extensions connector-call` passes on to its
    /// delegated scope) before it is killed.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_stdio_server_that_outlives_its_call_is_asked_to_stop_first() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let marker = dir.path().join("stopped");
        let script = format!(
            r#"trap 'echo TERM > "{marker}"; exit 0' TERM
read init; printf '%s\n' '{{"jsonrpc":"2.0","id":"ah-approved-call-initialize","result":{{}}}}'; read note; read call
while :; do sleep 0.2; done"#,
            marker = marker.display()
        );
        let outcome = call_stand_in(&script).await;
        assert!(
            matches!(outcome, StdioCallOutcome::Ambiguous(_)),
            "{outcome:?}"
        );
        assert_eq!(
            std::fs::read_to_string(&marker).ok().as_deref(),
            Some("TERM\n"),
            "the server was asked to stop with SIGTERM"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_stdio_server_that_read_the_call_and_said_nothing_is_ambiguous() {
        let init = r#"read init; printf '%s\n' '{"jsonrpc":"2.0","id":"ah-approved-call-initialize","result":{}}'; read note; read call"#;
        // Exits without answering, and goes quiet past the answer timeout.
        for script in [format!("{init}; exit 0"), format!("{init}; sleep 30")] {
            let outcome = call_stand_in(&script).await;
            assert!(
                matches!(outcome, StdioCallOutcome::Ambiguous(_)),
                "{script}: {outcome:?}"
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn bodies_parse_as_json_or_text() {
        assert_eq!(parse_body(b"{\"ok\":true}"), json!({"ok": true}));
        assert_eq!(parse_body(b"accepted"), json!("accepted"));
        assert_eq!(parse_body(b""), Value::Null);
        assert_eq!(
            result_value(202, &json!("accepted")),
            json!({"status": 202, "body": "accepted"})
        );
    }
}
