// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fixtures for the Connector Tool Gateway tests (enabled by the
//! `test-support` feature, and by this crate's own tests).
//!
//! # Why a local stub MCP server, and why it is not a mock of our own code
//!
//! The gateway's whole point is that a write-gated or forbidden tool call
//! **never reaches the external connector**, and that an approved call reaches
//! it **exactly once**. Both are claims about the connector's side of a
//! network boundary, so the tests need something on the other side that
//! records what arrived. [`StubMcpServer`] is that: a real HTTP listener on
//! `127.0.0.1` speaking the one MCP request the gateway sends (a JSON-RPC
//! `tools/call` POST), recording every request it receives and answering as an
//! MCP connector would, including honouring an `Idempotency-Key` the way a
//! receiver that offers one does. No real SaaS account, credential or network
//! beyond loopback is involved, and none of the gateway code under test is
//! replaced: the stub stands only where the third party's API would stand.
//!
//! The manifest fixtures are the spec's own `stripe-finance` and
//! `mercury-brex-treasury` rows plus a `cms-publisher` for the
//! `publication.approve` route, parsed and validated by the real schema.

use std::collections::HashSet;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use serde_json::{Value, json};

use crate::capability::ConnectorToolBackend;
use crate::schema::{ConnectorPolicy, ExtraManifest};

/// The spec's `stripe-finance` connector: read tools, three write-gated tools
/// (two with an `amount_field`) and three forbidden ones.
pub const STRIPE_FINANCE_TOML: &str = r#"
name = "stripe-finance"
version = "1.0.0"
description = "Stripe Finance & Billing Connector"
categories = ["saas-connector"]

[[mcp_servers]]
name = "stripe"
type = "stdio"
command = "ah-mcp-connector"
args = ["stripe"]

[connector_policy]
department = "finance"
allowed_egress_hosts = ["api.stripe.com", "files.stripe.com"]
read_only_tools = [
  "stripe.balance.get",
  "stripe.invoices.list",
  "stripe.customers.get",
]
write_gated_tools = [
  { tool = "stripe.refunds.create", approval_category = "spend.approve", amount_field = "$.amount_usd", artifact_dir = "departments/finance/outbox/refunds" },
  { tool = "stripe.credit_notes.create", approval_category = "spend.approve", amount_field = "$.amount_usd", artifact_dir = "departments/finance/outbox/credit-notes" },
  { tool = "stripe.disputes.submit_evidence", approval_category = "spend.approve", artifact_dir = "departments/finance/outbox/disputes" },
]
forbidden_tools = [
  "stripe.payouts.create",
  "stripe.transfers.create",
  "stripe.accounts.delete",
]
"#;

/// The spec's `mercury-brex-treasury` connector: read-only at the protocol
/// floor (`forbidden_tools = ["*"]`).
pub const MERCURY_TREASURY_TOML: &str = r#"
name = "mercury-brex-treasury"
version = "1.0.0"
description = "Read-only treasury connector."
categories = ["saas-connector"]

[connector_policy]
department = "finance"
allowed_egress_hosts = ["api.mercury.com"]
read_only_tools = ["mercury.accounts.list", "mercury.transactions.list"]
forbidden_tools = ["*"]
"#;

/// A CMS connector whose one write-gated tool routes to `publication.approve`
/// and carries no amount.
pub const CMS_PUBLISHER_TOML: &str = r#"
name = "cms-publisher"
version = "1.0.0"
description = "CMS publishing connector."
categories = ["saas-connector"]

[connector_policy]
department = "marketing"
allowed_egress_hosts = ["admin.example-cms.com"]
read_only_tools = ["cms.posts.list"]
write_gated_tools = [
  { tool = "cms.publish_post", approval_category = "publication.approve", artifact_dir = "departments/marketing/outbox/posts" },
]
forbidden_tools = ["cms.site.delete"]
"#;

/// A DocuSign-like connector whose write-gated tool routes to `legal.approve`
/// and carries no amount (the category has no spend-envelope gate).
pub const LEGAL_ESIGN_TOML: &str = r#"
name = "legal-esign"
version = "1.0.0"
description = "E-signature connector."
categories = ["saas-connector"]

[connector_policy]
department = "legal"
allowed_egress_hosts = ["api.docusign.net"]
read_only_tools = ["esign.envelopes.get"]
write_gated_tools = [
  { tool = "esign.envelopes.send", approval_category = "legal.approve", artifact_dir = "departments/legal/outbox/envelopes" },
]
forbidden_tools = []
"#;

/// Parse and validate a connector manifest with the real schema, and return
/// its `[connector_policy]`.
///
/// # Panics
///
/// If the manifest does not parse, does not validate or has no policy: a
/// fixture that cannot be a connector is a bug in the test.
pub fn connector_policy(manifest_toml: &str) -> ConnectorPolicy {
    let manifest: ExtraManifest = toml::from_str(manifest_toml).expect("fixture manifest parses");
    manifest.validate().expect("fixture manifest validates");
    manifest.connector_policy.expect("fixture declares [connector_policy]")
}

/// One request the stub received.
#[derive(Clone, Debug, PartialEq)]
pub struct RecordedCall {
    /// The request path.
    pub path: String,
    /// The JSON-RPC method (`tools/call`).
    pub method: String,
    /// The tool name of a `tools/call`.
    pub tool: String,
    /// Its arguments.
    pub arguments: Value,
    /// The `Idempotency-Key` header, if sent.
    pub idempotency_key: Option<String>,
    /// The `Authorization` header, if sent.
    pub authorization: Option<String>,
}

struct StubState {
    calls: Mutex<Vec<RecordedCall>>,
    performed: Mutex<HashSet<String>>,
    effects: Mutex<u32>,
    status: AtomicU16,
    /// How many of the next requests are performed but never answered.
    drop_responses: AtomicU32,
    stop: AtomicBool,
}

/// A local HTTP endpoint shaped like an MCP connector's `tools/call` receiver.
/// See the module docs for why it exists.
pub struct StubMcpServer {
    addr: SocketAddr,
    state: Arc<StubState>,
    thread: Option<JoinHandle<()>>,
}

impl StubMcpServer {
    /// Start listening on an ephemeral loopback port.
    ///
    /// # Panics
    ///
    /// If the listener cannot be bound.
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind stub MCP server");
        listener.set_nonblocking(true).expect("nonblocking stub listener");
        let addr = listener.local_addr().expect("stub address");
        let state = Arc::new(StubState {
            calls: Mutex::new(Vec::new()),
            performed: Mutex::new(HashSet::new()),
            effects: Mutex::new(0),
            status: AtomicU16::new(200),
            drop_responses: AtomicU32::new(0),
            stop: AtomicBool::new(false),
        });
        let shared = Arc::clone(&state);
        let thread = std::thread::spawn(move || {
            while !shared.stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let shared = Arc::clone(&shared);
                        std::thread::spawn(move || serve(stream, &shared));
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            addr,
            state,
            thread: Some(thread),
        }
    }

    /// The server's base URL, `http://127.0.0.1:<port>`.
    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// The server's socket address.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Answer every later request with this HTTP status (a connector that
    /// refuses, `500`, or accepts, `200`).
    pub fn answer_with_status(&self, status: u16) {
        self.state.status.store(status, Ordering::Relaxed);
    }

    /// Perform the next `count` requests and close the connection without
    /// answering them: a receiver that did the effect and whose answer was lost
    /// (the case an idempotency key exists for).
    pub fn lose_next_answers(&self, count: u32) {
        self.state.drop_responses.store(count, Ordering::Relaxed);
    }

    /// Every `tools/call` received, in arrival order.
    pub fn calls(&self) -> Vec<RecordedCall> {
        self.state.calls.lock().expect("stub calls").clone()
    }

    /// The `tools/call`s received for `tool`.
    pub fn calls_of(&self, tool: &str) -> Vec<RecordedCall> {
        self.calls().into_iter().filter(|call| call.tool == tool).collect()
    }

    /// How many effects the receiver performed: one per distinct
    /// `Idempotency-Key` (a repeat of a key is answered, not performed again),
    /// and one per keyless request. This is the number "exactly once" is
    /// asserted against.
    pub fn effect_count(&self) -> u32 {
        *self.state.effects.lock().expect("stub effects")
    }

    /// Stop listening.
    pub fn shutdown(mut self) {
        self.state.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for StubMcpServer {
    fn drop(&mut self) {
        self.state.stop.store(true, Ordering::Relaxed);
    }
}

fn header_end(buffer: &[u8]) -> Option<usize> {
    buffer.windows(4).position(|window| window == b"\r\n\r\n")
}

fn serve(mut stream: TcpStream, state: &StubState) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    let end = loop {
        if let Some(end) = header_end(&buffer) {
            break end;
        }
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(read) => buffer.extend_from_slice(&chunk[..read]),
        }
    };
    let head = String::from_utf8_lossy(&buffer[..end]).into_owned();
    let mut lines = head.lines();
    let request_line = lines.next().unwrap_or_default();
    let path = request_line.split_whitespace().nth(1).unwrap_or("/").to_string();
    let header = |name: &str| -> Option<String> {
        head.lines().skip(1).find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.trim().eq_ignore_ascii_case(name).then(|| value.trim().to_string())
        })
    };
    let length: usize = header("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
    let mut body = buffer[end + 4..].to_vec();
    while body.len() < length {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(read) => body.extend_from_slice(&chunk[..read]),
        }
    }
    let rpc: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let id = rpc.get("id").cloned().unwrap_or(Value::Null);
    let method = rpc.get("method").and_then(Value::as_str).unwrap_or_default().to_string();
    let params = rpc.get("params").cloned().unwrap_or(Value::Null);
    let tool = params.get("name").and_then(Value::as_str).unwrap_or_default().to_string();
    let idempotency_key = header("idempotency-key");
    state.calls.lock().expect("stub calls").push(RecordedCall {
        path,
        method,
        tool: tool.clone(),
        arguments: params.get("arguments").cloned().unwrap_or(Value::Null),
        idempotency_key: idempotency_key.clone(),
        authorization: header("authorization"),
    });
    let status = state.status.load(Ordering::Relaxed);
    let first_time = match &idempotency_key {
        Some(key) => state.performed.lock().expect("stub performed").insert(key.clone()),
        None => true,
    };
    if first_time && (200..300).contains(&status) {
        *state.effects.lock().expect("stub effects") += 1;
    }
    let lose = state
        .drop_responses
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |left| {
            left.checked_sub(1)
        })
        .is_ok();
    if lose {
        // The effect happened; the answer never leaves.
        return;
    }
    let answer = if (200..300).contains(&status) {
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": { "content": [{ "type": "text", "text": format!("performed {tool}") }], "isError": false },
        })
    } else {
        json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32000, "message": "connector refused" } })
    };
    let payload = answer.to_string();
    let reason = if status == 200 { "OK" } else { "Error" };
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
        payload.len()
    );
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
}

/// A [`ConnectorToolBackend`] that sends a read-only tool call to a
/// [`StubMcpServer`] as a JSON-RPC `tools/call` POST, as a real connector
/// client would.
pub struct StubMcpBackend {
    addr: SocketAddr,
}

impl StubMcpBackend {
    /// A backend for the server at `addr`.
    pub fn new(addr: SocketAddr) -> Self {
        Self { addr }
    }
}

impl ConnectorToolBackend for StubMcpBackend {
    fn call_tool(&self, tool: &str, arguments: &Value) -> Result<Value, String> {
        let body = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": tool, "arguments": arguments },
        })
        .to_string();
        let mut stream = TcpStream::connect(self.addr).map_err(|err| err.to_string())?;
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .map_err(|err| err.to_string())?;
        let request = format!(
            "POST /mcp HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            self.addr,
            body.len()
        );
        stream.write_all(request.as_bytes()).map_err(|err| err.to_string())?;
        let mut response = Vec::new();
        stream.read_to_end(&mut response).map_err(|err| err.to_string())?;
        let text = String::from_utf8_lossy(&response).into_owned();
        let payload = text.split_once("\r\n\r\n").map_or("", |(_, payload)| payload);
        let answer: Value = serde_json::from_str(payload).map_err(|err| err.to_string())?;
        match answer.get("result") {
            Some(result) => Ok(result.clone()),
            None => Err(answer.to_string()),
        }
    }
}
