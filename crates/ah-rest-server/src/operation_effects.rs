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
    match std::env::var(variable) {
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
