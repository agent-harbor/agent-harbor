// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Manager's HTTP client ([`HttpManagerLlm`]) against a real HTTP server
//! on 127.0.0.1: one `POST {base}/chat/completions` per decision, carrying
//! the prompt as the user message and the key as a bearer token, read back
//! as the first choice's assistant text
//! (<https://platform.openai.com/docs/api-reference/chat/create>). A provider
//! failure, or a reply with no assistant text, is a
//! [`ManagerLlmError::Provider`] rather than an empty decision.
//!
//! Mocks: none in the client. The server is a plain TCP listener that reads
//! one HTTP/1.1 request, records it, and writes one canned response.

use ah_manager_agent::decision::{HttpManagerLlm, ManagerLlm, ManagerLlmError, ManagerSituation};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

/// What the server received: the request line, the headers (names
/// lower-cased) and the body.
struct Received {
    request_line: String,
    headers: Vec<(String, String)>,
    body: String,
}

impl Received {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
}

/// Start a server that answers one request with `status` and the JSON
/// `body`. Returns the base URL to give the client (with a trailing slash,
/// which the client trims) and the task that yields what was received.
async fn serve_once(status: &'static str, body: String) -> (String, JoinHandle<Received>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind a local port");
    let base_url = format!(
        "http://{}/v1/",
        listener.local_addr().expect("local address")
    );
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept the client");
        let mut buffer = Vec::new();
        let mut chunk = [0_u8; 4096];
        let head_len = loop {
            let read = stream.read(&mut chunk).await.expect("read the request");
            assert!(read > 0, "the client closed before its headers ended");
            buffer.extend_from_slice(&chunk[..read]);
            if let Some(end) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
                break end + 4;
            }
        };
        let head = String::from_utf8_lossy(&buffer[..head_len]).into_owned();
        let mut lines = head.split("\r\n");
        let request_line = lines.next().unwrap_or_default().to_string();
        let headers: Vec<(String, String)> = lines
            .filter_map(|line| line.split_once(':'))
            .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_string()))
            .collect();
        let body_len: usize = headers
            .iter()
            .find(|(name, _)| name == "content-length")
            .map(|(_, value)| value.parse().expect("a numeric content-length"))
            .unwrap_or(0);
        while buffer.len() < head_len + body_len {
            let read = stream.read(&mut chunk).await.expect("read the request body");
            assert!(read > 0, "the client closed before its body ended");
            buffer.extend_from_slice(&chunk[..read]);
        }
        let request_body =
            String::from_utf8_lossy(&buffer[head_len..head_len + body_len]).into_owned();
        let response = format!(
            "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\
             connection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(response.as_bytes()).await.expect("write the response");
        let _ = stream.shutdown().await;
        Received {
            request_line,
            headers,
            body: request_body,
        }
    });
    (base_url, server)
}

/// A decision request is one chat-completions call, and the reply is the
/// first choice's assistant text, verbatim.
#[tokio::test]
async fn a_decision_is_one_chat_completion_whose_first_choice_is_the_reply() {
    let reply = r#"On track. {"action":"continue","message":"keep going"}"#;
    let (base_url, server) = serve_once(
        "200 OK",
        serde_json::json!({
            "choices": [
                { "message": { "role": "assistant", "content": reply } },
                { "message": { "role": "assistant", "content": "a second choice" } }
            ]
        })
        .to_string(),
    )
    .await;
    let llm = HttpManagerLlm::new(base_url, "manager-key", "manager-model");

    let text = llm
        .respond(ManagerSituation::HeartbeatDecision, "Decide the next step.")
        .await
        .expect("the provider answered");
    assert_eq!(text, reply);

    let received = server.await.expect("the server task");
    assert_eq!(received.request_line, "POST /v1/chat/completions HTTP/1.1");
    assert_eq!(received.header("authorization"), Some("Bearer manager-key"));
    let body: serde_json::Value =
        serde_json::from_str(&received.body).expect("the request body is JSON");
    assert_eq!(
        body,
        serde_json::json!({
            "model": "manager-model",
            "stream": false,
            "messages": [ { "role": "user", "content": "Decide the next step." } ]
        })
    );
}

/// A non-success status is a provider error naming the status and what the
/// provider said, not an empty reply the framework would try to parse.
#[tokio::test]
async fn a_failed_status_is_a_provider_error() {
    let (base_url, server) = serve_once(
        "503 Service Unavailable",
        r#"{"error":"overloaded"}"#.to_string(),
    )
    .await;
    let llm = HttpManagerLlm::new(base_url, "manager-key", "manager-model");

    let error = llm
        .respond(ManagerSituation::AnswerImplementerQuestion, "Answer it.")
        .await
        .expect_err("a 503 is not a reply");
    let ManagerLlmError::Provider(detail) = &error else {
        panic!("expected a provider error, got {error:?}");
    };
    assert!(detail.contains("503"), "{detail}");
    assert!(detail.contains("overloaded"), "{detail}");
    server.await.expect("the server task");
}

/// A reply with no assistant text (a tool-call-only message) is a provider
/// error too.
#[tokio::test]
async fn a_reply_without_assistant_text_is_a_provider_error() {
    let (base_url, server) = serve_once(
        "200 OK",
        serde_json::json!({
            "choices": [ { "message": { "role": "assistant", "content": null, "tool_calls": [] } } ]
        })
        .to_string(),
    )
    .await;
    let llm = HttpManagerLlm::new(base_url, "manager-key", "manager-model");

    let error = llm
        .respond(ManagerSituation::HeartbeatDecision, "Decide.")
        .await
        .expect_err("no assistant text is not a reply");
    let ManagerLlmError::Provider(detail) = &error else {
        panic!("expected a provider error, got {error:?}");
    };
    assert!(detail.contains("no assistant text"), "{detail}");
    server.await.expect("the server task");
}
