// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A local model-provider stand-in for tests that run the real Codex against
//! a provider of the user's own configuration (`[model_providers.<id>]` with
//! `base_url = "http://127.0.0.1:<port>/v1"`).
//!
//! It answers `POST …/responses` with a one-message Responses event stream
//! carrying a fixed reply, and anything else (a model listing) with an empty
//! JSON list, recording every request: its request line, its
//! `Authorization` header and its body.
//!
//! # Why a stand-in
//!
//! The tests that use it are about which configuration, credential and hooks
//! Codex runs with; what a real provider would add (a model run, an account
//! to bill) is neither needed nor available offline, and a test must never
//! present a credential to a real provider. Codex, its configuration loading,
//! its hooks and their trust are the real ones.

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// One request the stand-in received.
#[derive(Debug, Clone)]
pub struct Recorded {
    pub request_line: String,
    pub authorization: Option<String>,
    pub body: String,
}

/// The stand-in: a loopback HTTP/1.1 listener served by a thread of the
/// test, one short-lived thread per connection.
pub struct StandIn {
    pub port: u16,
    requests: Arc<Mutex<Vec<Recorded>>>,
}

impl StandIn {
    /// Start a stand-in whose Responses answer is the assistant message
    /// `reply`.
    pub fn start(reply: &'static str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind the stand-in");
        let port = listener.local_addr().expect("stand-in address").port();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&requests);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let recorded = Arc::clone(&recorded);
                std::thread::spawn(move || {
                    let _ = serve(stream, &recorded, reply);
                });
            }
        });
        Self { port, requests }
    }

    /// Every request received so far.
    pub fn requests(&self) -> Vec<Recorded> {
        self.requests.lock().map(|requests| requests.clone()).unwrap_or_default()
    }

    /// The `POST …/responses` requests received so far.
    pub fn responses_requests(&self) -> Vec<Recorded> {
        self.requests()
            .into_iter()
            .filter(|request| {
                request.request_line.starts_with("POST ")
                    && request.request_line.contains("/responses")
            })
            .collect()
    }
}

/// Read one HTTP/1.1 request from `stream`, record it, answer it, close.
fn serve(stream: TcpStream, recorded: &Mutex<Vec<Recorded>>, reply: &str) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request_line = String::new();
    reader.read_line(&mut request_line)?;
    let mut headers = BTreeMap::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 || line.trim().is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }
    let length: usize =
        headers.get("content-length").and_then(|value| value.parse().ok()).unwrap_or(0);
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    let request = Recorded {
        request_line: request_line.trim().to_string(),
        authorization: headers.get("authorization").cloned(),
        body: String::from_utf8_lossy(&body).into_owned(),
    };
    let is_responses =
        request.request_line.starts_with("POST ") && request.request_line.contains("/responses");
    if let Ok(mut all) = recorded.lock() {
        all.push(request);
    }
    let mut stream = stream;
    if is_responses {
        let events = [
            serde_json::json!({"type": "response.created", "response": {"id": "resp_stand_in"}}),
            serde_json::json!({"type": "response.output_item.done", "item": {
                "type": "message", "role": "assistant", "id": "msg_stand_in",
                "content": [{"type": "output_text", "text": reply}]
            }}),
            serde_json::json!({"type": "response.completed", "response": {
                "id": "resp_stand_in",
                "usage": {"input_tokens": 1, "input_tokens_details": null,
                          "output_tokens": 1, "output_tokens_details": null,
                          "total_tokens": 2}
            }}),
        ];
        let mut sse = String::new();
        for event in events {
            sse.push_str(&format!(
                "event: {}\ndata: {event}\n\n",
                event["type"].as_str().unwrap_or("")
            ));
        }
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\
             Connection: close\r\n\r\n{sse}",
            sse.len()
        )?;
    } else {
        let body = r#"{"object":"list","data":[],"models":[]}"#;
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
             Connection: close\r\n\r\n{body}",
            body.len()
        )?;
    }
    stream.flush()
}
